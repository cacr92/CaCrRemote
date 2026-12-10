import { createRoot } from "react-dom/client";
import { App } from "./App";
import { installLegacyI18n } from "./lib/i18n";
import "./styles.css";

installLegacyI18n();

const root = document.getElementById("root");
if (root) {
  createRoot(root).render(<App />);
}
