import { act, render } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useRecordingStore } from "@/stores/recording";
import { useUIStore } from "@/stores/ui";
import { StillRecordingModal } from "./StillRecordingModal";

const keep = vi.fn().mockResolvedValue(undefined);

vi.mock("@/features/active-conversation/useRecordingMutations", () => ({
  useStopRecording: () => ({ mutate: vi.fn(), isPending: false }),
}));

vi.mock("@/ipc", () => ({
  commands: { silenceAutoStop: { keep: (id: string) => keep(id) } },
  describeError: () => "",
  normalizeError: (error: unknown) => error,
}));

function startRecording() {
  const store = useRecordingStore.getState();
  store.arm(null);
  store.markRecording({ sessionId: 7, conversationId: "conv-1", startedAtMs: 0 });
}

describe("StillRecordingModal", () => {
  beforeEach(() => {
    keep.mockClear();
    useUIStore.setState({ toasts: [], modal: null, modalProps: undefined });
    useRecordingStore.getState().reset();
  });

  it("closes itself once the recording is no longer running", () => {
    startRecording();
    useUIStore.getState().openModal("still-recording");
    render(<StillRecordingModal />);
    expect(useUIStore.getState().modal).toBe("still-recording");

    act(() => useRecordingStore.getState().reset());

    expect(useUIStore.getState().modal).toBeNull();
  });

  it("leaves an unrelated dialog alone when a recording changes state", () => {
    // The component is always mounted. A recording finishing processing while
    // someone is mid-way through another dialog must not close that dialog.
    startRecording();
    useUIStore.getState().openModal("stop-confirmation");
    render(<StillRecordingModal />);

    act(() => useRecordingStore.getState().reset());

    expect(useUIStore.getState().modal).toBe("stop-confirmation");
  });

  it("does not close an unrelated dialog just by mounting while idle", () => {
    useUIStore.getState().openModal("stop-confirmation");
    render(<StillRecordingModal />);
    expect(useUIStore.getState().modal).toBe("stop-confirmation");
  });
});
