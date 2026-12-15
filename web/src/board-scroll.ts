import { iconNode } from "./icons";

/** Keyboard-accessible controls for the horizontal board canvas. */
export function boardScrollControls(lists: HTMLElement): HTMLElement {
  const controls = document.createElement("div");
  controls.className = "list-scroll-controls";
  for (const [direction, label, icon] of [[-1, "Scroll lists left", "arrow-left"], [1, "Scroll lists right", "arrow-right"]] as const) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "list-scroll-button";
    button.setAttribute("aria-label", label);
    button.title = label;
    button.append(iconNode(icon));
    button.onclick = () => lists.scrollBy({ left: direction * Math.max(280, lists.clientWidth * 0.7), behavior: "smooth" });
    controls.append(button);
  }
  return controls;
}
