import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import "./design/global.css";
import { MeetingNotificationOverlay } from "@/features/meeting-notification/MeetingNotificationOverlay";
import { StillRecordingOverlay } from "@/features/meeting-notification/StillRecordingOverlay";

const container = document.getElementById("root");
if (!container) throw new Error("#root is missing from index.html");

// The floating overlay is a second, much smaller "app" sharing this one entry
// point rather than a route inside the main shell's router — see
// MeetingNotificationOverlay's own doc comment. One window shows either card;
// `commands::meeting_detection` creates it with `?view=<card>`.
const view = new URLSearchParams(window.location.search).get("view");

function Root() {
  switch (view) {
    case "meeting-notification":
      return <MeetingNotificationOverlay />;
    case "still-recording":
      return <StillRecordingOverlay />;
    default:
      return <App />;
  }
}

createRoot(container).render(
  <StrictMode>
    <Root />
  </StrictMode>,
);
