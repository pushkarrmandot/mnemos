import type { UnlistenFn } from "@tauri-apps/api/event";
import { useEffect, useRef } from "react";
import { useStopRecording } from "@/features/active-conversation/useRecordingMutations";
import { events } from "@/ipc/events";
import { t } from "@/lib/i18n";
import { useRecordingStore } from "@/stores/recording";
import { useUIStore } from "@/stores/ui";

/**
 * Handles the backend's silence detector (`commands::silence`): the 5-minute
 * "Still recording?" prompt, its dismissal, the overlay's "Stop and save",
 * and the 10-minute automatic stop.
 *
 * Every stop here goes through `useStopRecording`, the same hook the Stop
 * button uses, so an automatic stop marks the store, navigates to the
 * conversation, carries the notes draft and handles the too-short case
 * exactly as a manual one does. The backend only ever asks.
 *
 * Mounted at shell scope: closing the main window hides it, so these
 * listeners are alive precisely when someone has forgotten about a recording.
 */
export function useSilenceAutoStopChannel(): void {
  const stop = useStopRecording();

  // See `useTrayCommandChannel`: mutation objects change identity every
  // render, the subscriptions must not.
  const latest = useRef({ stop });
  latest.current = { stop };

  useEffect(() => {
    /** The session the event is about, if it is still a running recording. */
    const runningSession = (conversationId: string): number | null => {
      const { sessionId, state, conversationId: current } = useRecordingStore.getState();
      // Events can trail a state change already in flight; a prompt for a
      // recording that is paused, stopping or gone is stale.
      if (sessionId == null || state !== "recording" || current !== conversationId) return null;
      return sessionId;
    };

    const closePromptModal = () => {
      if (useUIStore.getState().modal === "still-recording") useUIStore.getState().closeModal();
    };

    const subscriptions: Promise<UnlistenFn>[] = [
      events.recordingSilencePrompt.listen(({ payload }) => {
        if (runningSession(payload.conversation_id) == null) return;
        // Never replace a dialog the user is already answering (quit
        // confirmation, say). The overlay still shows, and the automatic
        // stop does not depend on this modal.
        if (useUIStore.getState().modal !== null) return;
        useUIStore.getState().openModal("still-recording");
      }),

      events.recordingSilenceCleared.listen(() => {
        closePromptModal();
      }),

      events.recordingSilenceStopRequested.listen(({ payload }) => {
        const sessionId = runningSession(payload.conversation_id);
        if (sessionId == null) return;
        closePromptModal();
        latest.current.stop.mutate(sessionId);
      }),

      events.recordingSilenceAutoStop.listen(({ payload }) => {
        const sessionId = runningSession(payload.conversation_id);
        if (sessionId == null) return;
        closePromptModal();
        latest.current.stop.mutate(sessionId, {
          onSuccess: (result) => {
            // A discarded recording already says why it was dropped.
            if (result.discarded_no_audio) return;
            useUIStore.getState().pushToast({
              kind: "info",
              title: t("silencePrompt.autoStopped"),
              body: t("silencePrompt.autoStoppedBody"),
              ttlMs: 8000,
            });
          },
        });
      }),
    ];

    return () => {
      for (const subscription of subscriptions) {
        void subscription.then((unlisten) => unlisten()).catch(() => {});
      }
    };
  }, []);
}
