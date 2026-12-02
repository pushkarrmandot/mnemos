import { type ReactNode, useCallback, useEffect } from "react";
import { ThemeProvider } from "@/components/app/ThemeProvider";
import { commands } from "@/ipc/client";

/**
 * The shared chrome of every card shown in the floating overlay window (the
 * meeting-detected prompt and the "Still recording?" prompt): transparent
 * window background, the rounded elevated card, and the self-measurement
 * that sizes the native window to it. One window, one implementation of how
 * it is sized.
 */
export function OverlayCard({ children }: { children: ReactNode }) {
  // This window is created transparent (Rust side) so only the rounded card
  // below shows against the desktop — but `body` carries an opaque
  // `bg-canvas` globally for the main app shell (reset.css), which would
  // otherwise fill the whole window as a big square block. Overridden here,
  // scoped to the overlay, rather than touching the shared reset.
  useEffect(() => {
    document.documentElement.style.background = "transparent";
    document.body.style.background = "transparent";
  }, []);

  // The card's height is decided by CSS; the window's used to be a constant
  // in Rust. When the two drifted the window stayed tall and the card grew a
  // band of empty white under the buttons. So the card measures itself and
  // tells the window how tall to be — there is now one source of truth, and
  // it is the one that can actually see the content.
  const measure = useCallback((card: HTMLDivElement | null) => {
    if (!card) return;
    const report = () => {
      void commands.meetingDetection.resize(card.getBoundingClientRect().height);
    };
    report();
    const observer = new ResizeObserver(report);
    observer.observe(card);
    // A long title can rewrap once the app font finishes loading, after the
    // first measurement.
    void document.fonts?.ready.then(report);
  }, []);

  return (
    <ThemeProvider>
      {/* `w-screen` fills the transparent window's fixed width exactly; the
          height is the other way round — see `measure` above. */}
      <div
        className="flex w-screen flex-col gap-2.5 rounded-xl border border-subtle bg-elevated p-3 shadow-floating"
        ref={measure}
      >
        {children}
      </div>
    </ThemeProvider>
  );
}
