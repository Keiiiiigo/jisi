/**
 * Browser-only harness for the 设置 page and sidebar: the real App with a fake Tauri backend.
 * Open via `npm run dev:web` → /tests/fixtures/settings-preview.html?agent=expired&pairing=claude
 * (agent=expired | ok, pairing=claude | renew | none, shortcut=on | off；
 *  配色小样：tasks=demo, icons=line, date=1, theme=indigo，见 theme-preview.ts)
 */
import "./fake-tauri";
import { createRoot } from "react-dom/client";
import { App } from "../../src/app";
import "../../src/styles.css";
import "./theme-preview";

createRoot(document.getElementById("root")!).render(<App />);
