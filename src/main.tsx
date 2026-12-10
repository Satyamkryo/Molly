import React from "react";
import ReactDOM from "react-dom/client";
import { applyTheme, loadTheme } from "./design-system/tokens";
import "./design-system/tokens.css";
import App from "./App";
import "./styles.css";

applyTheme(loadTheme());

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
