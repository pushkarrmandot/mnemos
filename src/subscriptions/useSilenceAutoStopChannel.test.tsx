import { QueryClientProvider } from "@tanstack/react-query";
import { renderHook } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EventName, EventPayloads } from "@/ipc/events";
import { queryClient } from "@/queries/client";
import { useRecordingStore } from "@/stores/recording";
import { useUIStore } from "@/stores/ui";
import { useSilenceAutoStopChannel } from "./useSilenceAutoStopChannel";

type Handler = (event: { payload: unknown }) => void;
const handlers = new Map<string, Handler>();
const stopMutate = vi.fn();

vi.mock("@/ipc/events", () => {
  const listener = (name: string) => ({
    listen: (handler: Handler) => {
      handlers.set(name, handler);
      return Promise.resolve(() => {});
    },
  });
  return {
    events: new Proxy({} as Record<string, unknown>, {
      get: (_target, name: string) => listener(name),
    }),
  };
});

vi.mock("@/features/active-conversation/useRecordingMutations", () => ({
  useStopRecording: () => ({ mutate: stopMutate }),
}));

function emit<K extends EventName>(name: K, payload: EventPayloads[K]) {
  const handler = handlers.get(name);
  if (!handler) throw new Error(`never subscribed to ${name}`);
  handler({ payload });
}

const wrapper = ({ children }: { children: ReactNode }) => (
  <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
);

function startRecording() {
  const store = useRecordingStore.getState();
  store.arm(null);
  store.markRecording({ sessionId: 7, conversationId: "conv-1", startedAtMs: 0 });
}

describe("useSilenceAutoStopChannel", () => {
  beforeEach(() => {
    handlers.clear();
    stopMutate.mockClear();
    useUIStore.setState({ toasts: [], modal: null, modalProps: undefined });
    useRecordingStore.getState().reset();
  });

  it("opens the Still recording modal when the prompt arrives during a recording", () => {
    startRecording();
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });

    emit("recordingSilencePrompt", { conversation_id: "conv-1" });

    expect(useUIStore.getState().modal).toBe("still-recording");
    expect(stopMutate).not.toHaveBeenCalled();
  });

  it("ignores a prompt when nothing is recording or for another conversation", () => {
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });
    emit("recordingSilencePrompt", { conversation_id: "conv-1" });
    expect(useUIStore.getState().modal).toBeNull();

    startRecording();
    emit("recordingSilencePrompt", { conversation_id: "someone-else" });
    expect(useUIStore.getState().modal).toBeNull();
  });

  it("does not replace a dialog that is already open", () => {
    startRecording();
    useUIStore.getState().openModal("confirm-quit-while-recording");
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });

    emit("recordingSilencePrompt", { conversation_id: "conv-1" });

    expect(useUIStore.getState().modal).toBe("confirm-quit-while-recording");
  });

  it("closes the modal when the backend clears the prompt", () => {
    startRecording();
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });
    emit("recordingSilencePrompt", { conversation_id: "conv-1" });

    emit("recordingSilenceCleared", { conversation_id: "conv-1" });

    expect(useUIStore.getState().modal).toBeNull();
  });

  it("leaves an unrelated modal alone when the prompt is cleared", () => {
    startRecording();
    useUIStore.getState().openModal("stop-confirmation");
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });

    emit("recordingSilenceCleared", { conversation_id: "conv-1" });

    expect(useUIStore.getState().modal).toBe("stop-confirmation");
  });

  it("stops the recording on auto-stop only while it is recording", () => {
    startRecording();
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });

    emit("recordingSilenceAutoStop", { conversation_id: "conv-1" });
    expect(stopMutate).toHaveBeenCalledTimes(1);
    expect(stopMutate.mock.calls[0]?.[0]).toBe(7);

    stopMutate.mockClear();
    useRecordingStore.getState().pause();
    emit("recordingSilenceAutoStop", { conversation_id: "conv-1" });
    expect(stopMutate).not.toHaveBeenCalled();

    useRecordingStore.getState().resume();
    useRecordingStore.getState().markStopping();
    emit("recordingSilenceAutoStop", { conversation_id: "conv-1" });
    expect(stopMutate).not.toHaveBeenCalled();
  });

  it("does not stop on auto-stop when no recording is active", () => {
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });
    emit("recordingSilenceAutoStop", { conversation_id: "conv-1" });
    expect(stopMutate).not.toHaveBeenCalled();
  });

  it("explains an auto-stop with an info toast once the stop succeeds", () => {
    startRecording();
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });
    emit("recordingSilenceAutoStop", { conversation_id: "conv-1" });

    const options = stopMutate.mock.calls[0]?.[1] as {
      onSuccess: (r: { discarded_no_audio: boolean }) => void;
    };
    options.onSuccess({ discarded_no_audio: false });

    const toasts = useUIStore.getState().toasts;
    expect(toasts).toHaveLength(1);
    expect(toasts[0]?.kind).toBe("info");
    expect(toasts[0]?.title).toMatch(/10 minutes of silence/);
  });

  it("stays quiet about an auto-stop whose recording was discarded as empty", () => {
    startRecording();
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });
    emit("recordingSilenceAutoStop", { conversation_id: "conv-1" });

    const options = stopMutate.mock.calls[0]?.[1] as {
      onSuccess: (r: { discarded_no_audio: boolean }) => void;
    };
    options.onSuccess({ discarded_no_audio: true });

    expect(useUIStore.getState().toasts).toHaveLength(0);
  });

  it("stops without asking again when Stop and save is chosen on the overlay", () => {
    startRecording();
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });
    emit("recordingSilencePrompt", { conversation_id: "conv-1" });

    emit("recordingSilenceStopRequested", { conversation_id: "conv-1" });

    expect(stopMutate).toHaveBeenCalledTimes(1);
    expect(useUIStore.getState().modal).toBeNull();
  });

  it("ignores an overlay stop once the recording is no longer running", () => {
    startRecording();
    useRecordingStore.getState().markStopping();
    renderHook(() => useSilenceAutoStopChannel(), { wrapper });

    emit("recordingSilenceStopRequested", { conversation_id: "conv-1" });

    expect(stopMutate).not.toHaveBeenCalled();
  });
});
