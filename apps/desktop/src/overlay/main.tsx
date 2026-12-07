/**
 * Overlay window entry (overlay.html). No StrictMode: a double mount would
 * register the event listeners and call `overlay_ready` twice.
 */
import ReactDOM from "react-dom/client";
import { OverlayApp } from "./OverlayApp";

ReactDOM.createRoot(document.getElementById("root")!).render(<OverlayApp />);
