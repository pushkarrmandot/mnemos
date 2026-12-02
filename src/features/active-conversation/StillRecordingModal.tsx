import { useEffect } from "react";
import { Button } from "@/components/app/Button";
import { Modal } from "@/components/app/Modal";
import { useStopRecording } from "@/features/active-conversation/useRecordingMutations";
import { commands, describeError, normalizeError } from "@/ipc";
import { t } from "@/lib/i18n";
import { useRecordingStore } from "@/stores/recording";
import { useUIStore } from "@/stores/ui";

/**
 * `<StillRecordingModal>` — the in-app half of the silence prompt (the
 * floating overlay is the other; see `commands::silence`). Opened by
 * `useSilenceAutoStopChannel` and closed by it too, when the backend says
 * the prompt is over, so the two surfaces never disagree about whether it is
 * still up.
 *
 * Escape and clicking outside mean "Keep recording", like the other
 * stop-adjacent dialogs: dismissing without an answer must never be the
 * thing that ends a meeting.
 */
export function StillRecordingModal() {
  const open = useUIStore((s) => s.modal === "still-recording");
  const closeModal = useUIStore((s) => s.closeModal);
  const sessionId = useRecordingStore((s) => s.sessionId);
  const conversationId = useRecordingStore((s) => s.conversationId);
  const recordingState = useRecordingStore((s) => s.state);
  const stopRecording = useStopRecording();

  // The prompt is about a recording that is running. Pausing or stopping it
  // by any other route leaves nothing to answer.
  //
  // Guarded on `open`: `closeModal` closes whichever dialog is up, and this
  // component is always mounted. Without the guard, any recording changing
  // state (finishing processing, say) would close an unrelated dialog the
  // user is in the middle of — a new-project form, a confirmation.
  useEffect(() => {
    if (open && recordingState !== "recording") closeModal();
  }, [open, recordingState, closeModal]);

  const keep = async () => {
    closeModal();
    if (conversationId == null) return;
    try {
      await commands.silenceAutoStop.keep(conversationId);
    } catch (error) {
      useUIStore.getState().pushToast({
        kind: "error",
        title: "Couldn't keep recording",
        body: describeError(normalizeError(error)),
        ttlMs: 6000,
      });
    }
  };

  return (
    <Modal
      description={t("silencePrompt.body")}
      footer={
        <>
          <Button onClick={() => void keep()} variant="secondary">
            {t("silencePrompt.keep")}
          </Button>
          <Button
            disabled={sessionId == null || stopRecording.isPending}
            onClick={() => {
              if (sessionId == null) return;
              closeModal();
              stopRecording.mutate(sessionId);
            }}
            variant="destructive"
          >
            {t("silencePrompt.stop")}
          </Button>
        </>
      }
      onOpenChange={(next) => {
        if (!next) void keep();
      }}
      open={open}
      title={t("silencePrompt.title")}
    />
  );
}
