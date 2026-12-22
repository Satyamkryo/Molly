import React from "react";
import ReactDOM from "react-dom/client";
import { applyTheme, loadTheme } from "./design-system/tokens";
import "./design-system/fonts.css";
import "./design-system/tokens.css";
import App from "./App";
import "./styles.css";
import { themeSeed } from "./dev/screenSeed";

// Apply the saved theme before the first render (dev screenshot
// seeds may override it through the seed helper).
applyTheme(themeSeed() ?? loadTheme());

// File drops must never navigate the webview to the dropped file
// (the WebView2 default when a drop lands outside a handler). The
// composer imports dropped pictures itself; everywhere else the
// drop is simply swallowed.
window.addEventListener("dragover", (event) => event.preventDefault());
window.addEventListener("drop", (event) => event.preventDefault());

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
