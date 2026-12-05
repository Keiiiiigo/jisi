import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./app";
import { installMotion, installWindowFocusState } from "./lib/motion/runtime";
import "./styles.css";

const root = document.getElementById("root");
if (!root) throw new Error("Missing #root element");

installWindowFocusState();
installMotion();

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
