import { createElement, type IconNode } from "lucide";

type Child = Node | string | null | undefined | false;
type Props = Record<string, unknown>;

/** Builds an element. Strings become text nodes, so recovered names are never parsed as HTML. */
export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K, props: Props = {}, ...children: Child[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue;
    if (key.startsWith("on") && typeof value === "function") {
      el.addEventListener(key.slice(2), value as EventListener);
    } else if (key === "class") el.className = String(value);
    else el.setAttribute(key, value === true ? "" : String(value));
  }
  append(el, children);
  return el;
}
export function append(el: Element, children: Child[]): void {
  for (const c of children) if (c) el.append(c);
}
/** Replaces the content, skipping absent children. The DOM method would print "null". */
export function fill(el: Element, ...children: Child[]): void {
  el.replaceChildren(...children.filter((c): c is Node | string => !!c));
}
export function icon(node: IconNode, size = 18): SVGElement {
  const svg = createElement(node);
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("stroke-width", "1.6");
  svg.setAttribute("aria-hidden", "true");
  return svg;
}
export function button(
  label: string, onclick: () => void, kind: "primary" | "plain" | "quiet" = "plain", props: Props = {},
): HTMLButtonElement {
  return h("button", { type: "button", class: `btn ${kind}`, onclick, ...props }, label);
}
export function notice(kind: "info" | "warn" | "error", title: string, ...body: Child[]): HTMLElement {
  return h("div", { class: `notice ${kind}`, role: kind === "error" ? "alert" : "status" },
    h("strong", {}, title), ...body);
}
export function header(title: string, sub: string, ...actions: Child[]): HTMLElement {
  return h("header", { class: "page-head" },
    h("div", {}, h("h1", { tabindex: "-1" }, title), h("p", {}, sub)),
    h("div", { class: "actions" }, ...actions));
}
export function list(items: string[]): HTMLElement {
  return h("ul", {}, ...items.map((i) => h("li", {}, i)));
}
