import { ArrowLeft, CircleAlert, Info, TriangleAlert, createElement, type IconNode } from "lucide";
import { t } from "../i18n";
import { leaving } from "./leave";

export type Child = Node | string | null | undefined | false;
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
  for (const c of children) if (c) el.append(c);
  return el;
}
/** Replaces the content, skipping absent children. The DOM method would print "null". */
export function fill(el: Element, ...children: Child[]): void {
  el.replaceChildren(...children.filter((c): c is Node | string => !!c));
}
export function icon(node: IconNode, size = 18): SVGElement {
  const svg = createElement(node);
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("stroke-width", "1.75");
  svg.setAttribute("aria-hidden", "true");
  return svg;
}
export type ButtonKind = "primary" | "plain" | "quiet";
export function button(
  label: string, onclick: () => void, kind: ButtonKind = "plain", props: Props = {}, glyph?: IconNode,
): HTMLButtonElement {
  return h("button", { type: "button", class: `btn ${kind}`, onclick, ...props }, glyph && icon(glyph, 16), label);
}
export function iconButton(label: string, glyph: IconNode, onclick: () => void, props: Props = {}): HTMLButtonElement {
  return h("button", { type: "button", class: "icon-btn", "aria-label": label, title: label, onclick, ...props }, icon(glyph));
}
export function tile(glyph: IconNode, tone = ""): HTMLElement {
  return h("span", { class: `tile ${tone}` }, icon(glyph, 19));
}
/** A titled group: a quiet label above one glass panel. */
export function group(label: string | null, ...children: Child[]): HTMLElement {
  return h("section", { class: "group" }, label && h("h2", { class: "label" }, label), h("div", { class: "glass" }, ...children));
}
/** A row inside a panel: icon tile, title with a second line, and a trailing control. */
export function row(glyph: IconNode, title: string, sub: Child, tail?: Child, tone = ""): HTMLElement {
  return h("div", { class: "row", role: "listitem" }, tile(glyph, tone),
    h("div", { class: "row-text" }, h("strong", {}, h("bdi", {}, title)), sub && h("span", {}, sub)), tail);
}
export function rows(...children: Child[]): HTMLElement {
  return h("div", { role: "list" }, ...children);
}
export function toggle(id: string, title: string, hint: string, on: boolean): { input: HTMLInputElement; el: HTMLElement } {
  const input = h("input", { type: "checkbox", role: "switch", id, class: "switch", "aria-describedby": `${id}-hint` });
  input.checked = on;
  return {
    input,
    el: h("div", { class: "row" }, h("div", { class: "row-text" },
      h("label", { for: id }, title), h("span", { id: `${id}-hint` }, hint)), input),
  };
}
export function notice(kind: "info" | "warn" | "error", title: string, ...body: Child[]): HTMLElement {
  return h("div", { class: `notice ${kind}`, role: kind === "error" ? "alert" : "status" },
    icon(kind === "info" ? Info : kind === "warn" ? TriangleAlert : CircleAlert),
    h("div", {}, h("strong", {}, title), ...body.map((b) => (typeof b === "string" ? h("p", {}, b) : b))));
}
/** Collapsed limits and warnings, so they are always present but never in the way. */
export function limits(title: string, items: string[]): HTMLElement | null {
  return items.length ? h("details", { class: "limits" }, h("summary", {}, icon(TriangleAlert, 16), title, h("span", { class: "pill" }, String(items.length))), list(items)) : null;
}
export function header(title: string, sub: string, ...actions: Child[]): HTMLElement {
  return h("header", { class: "page-head" },
    h("div", {}, h("h1", { tabindex: "-1" }, title), sub && h("p", {}, sub)), h("div", { class: "actions" }, ...actions));
}
/** Title bar for a step inside a page, with a way back. */
export function subhead(title: string, sub: string, back: () => void, ...actions: Child[]): HTMLElement {
  return h("header", { class: "subhead" }, iconButton(t("Back"), ArrowLeft, () => leaving(back)),
    h("div", {}, h("h1", { tabindex: "-1" }, h("bdi", {}, title)), sub && h("p", {}, h("bdi", {}, sub))),
    h("div", { class: "actions" }, ...actions));
}
export function empty(glyph: IconNode, title: string, body: Child, ...actions: Child[]): HTMLElement {
  return h("div", { class: "empty" }, tile(glyph, "large"), h("h2", {}, title), typeof body === "string" ? h("p", {}, body) : body,
    h("div", { class: "actions" }, ...actions));
}
export function loading(text: string): HTMLElement {
  return h("div", { class: "loading-state", role: "status" }, h("span", { class: "spinner" }), text);
}
export function list(items: string[]): HTMLElement {
  return h("ul", {}, ...items.map((i) => h("li", {}, i)));
}
