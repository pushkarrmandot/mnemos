import { useState } from "react";
import { commands } from "@/ipc/client";
import { t } from "@/lib/i18n";
import { OverlayCard } from "./OverlayCard";

/**
 * The floating half of the "Still recording?" prompt, shown in the same
 * overlay window as the meeting-detected card (see
 * `commands::meeting_detection::show_silence_overlay`). It exists because the
 * moment someone has forgotten a recording is the moment the main window is
 * hidden or another app has focus.
 *
 * This is a separate webview with no recording store, so "Stop and save"
 * asks the backend to hand the stop to the main window rather than stopping
 * itself. Neither button closes the window directly: the backend clears the
 * prompt on every surface once it has acted, which is also what closes this
 * window when sound returns or the recording ends some other way.
 */
export function StillRecordingOverlay() {
  const conversationId = new URLSearchParams(window.location.search).get("conversation_id") ?? "";
  const [busy, setBusy] = useState(false);

  const answer = async (action: "keep" | "stop") => {
    setBusy(true);
    try {
      await commands.silenceAutoStop[action](conversationId);
    } catch {
      setBusy(false);
    }
  };

  return (
    <OverlayCard>
      <div className="min-w-0">
        <p className="type-body font-semibold text-primary leading-tight">
          {t("silencePrompt.title")}
        </p>
        <p className="type-caption mt-1 font-normal text-tertiary leading-snug">
          {t("silencePrompt.body")}
        </p>
      </div>

      <div className="flex items-center justify-end gap-1.5">
        <button
          className="type-caption motion-quick h-7 rounded-md border border-subtle px-2.5 font-semibold text-secondary transition-colors hover:bg-hover hover:text-primary disabled:opacity-40"
          disabled={busy}
          onClick={() => void answer("keep")}
          type="button"
        >
          {t("silencePrompt.keep")}
        </button>
        <button
          className="type-caption motion-quick h-7 rounded-md bg-accent-primary px-2.5 font-semibold text-inverse transition-colors hover:bg-accent-primary-hover disabled:opacity-40"
          disabled={busy}
          onClick={() => void answer("stop")}
          type="button"
        >
          {t("silencePrompt.stop")}
        </button>
      </div>
    </OverlayCard>
  );
}
