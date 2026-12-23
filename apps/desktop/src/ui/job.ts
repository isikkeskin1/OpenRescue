import { api, errorCode, errorText, type JobStatus } from "../api";
import { bytes, count, t } from "../i18n";
import { button, fill, h } from "./dom";
import { working } from "./leave";

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));
const R = 52;
const LENGTH = 2 * Math.PI * R;

function ring(): { svg: SVGSVGElement; arc: SVGCircleElement } {
  const ns = "http://www.w3.org/2000/svg";
  const make = <K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string>) => {
    const el = document.createElementNS(ns, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    return el;
  };
  const svg = make("svg", { viewBox: "0 0 120 120", class: "ring", "aria-hidden": "true" });
  const grad = make("linearGradient", { id: "ring-grad", x1: "0", y1: "0", x2: "1", y2: "1" });
  grad.append(make("stop", { offset: "0", "stop-color": "var(--a1)" }), make("stop", { offset: "1", "stop-color": "var(--a2)" }));
  const defs = make("defs", {});
  defs.append(grad);
  const arc = make("circle", { cx: "60", cy: "60", r: String(R), class: "arc", stroke: "url(#ring-grad)", "stroke-dasharray": String(LENGTH) });
  svg.append(defs, make("circle", { cx: "60", cy: "60", r: String(R), class: "track" }), arc);
  return { svg, arc };
}

/** Shows real progress for a native job and resolves when it ends. */
export async function runJob(host: HTMLElement, start: Promise<number>): Promise<JobStatus> {
  const { svg, arc } = ring();
  const percent = h("span", { class: "ring-text num" });
  const stage = h("strong", { "aria-live": "polite" }, t("Starting"));
  const amount = h("span", { class: "num" });
  const meter = h("div", { class: "ring-wrap", role: "progressbar", "aria-label": t("Progress"), "aria-valuemin": "0", "aria-valuemax": "100" }, svg, percent);
  let id: number | null = null;
  let cancelled = false;
  // Also works before the native side has answered with a number.
  const cancel = () => {
    cancelled = true;
    stop.disabled = true;
    stop.textContent = t("Cancelling");
    if (id !== null) void api.cancel(id);
  };
  const stop = button(t("Cancel"), cancel);
  const ended = working(cancel);
  fill(host, h("section", { class: "job glass" }, meter, h("div", { class: "job-text" }, stage, amount), stop));
  try {
    id = await start;
    if (cancelled) void api.cancel(id);
    for (;;) {
      const s = await api.job(id);
      if (s.state !== "running") {
        fill(host);
        return s;
      }
      if (stage.textContent !== s.stage) stage.textContent = s.stage;
      const show = s.bytes ? bytes : count;
      // Without a known total the ring turns and shows no percentage.
      svg.classList.toggle("unknown", !s.total);
      const part = s.total ? Math.min(1, s.done / s.total) : 0.25;
      arc.style.strokeDashoffset = String(LENGTH * (1 - part));
      percent.textContent = s.total ? `${Math.floor(part * 100)}%` : "";
      if (s.total) meter.setAttribute("aria-valuenow", String(Math.floor(part * 100)));
      else meter.removeAttribute("aria-valuenow");
      amount.textContent = s.total ? t("{done} of {total}", { done: show(s.done), total: show(s.total) }) : s.done ? show(s.done) : "";
      await wait(200);
    }
  } catch (e) {
    fill(host);
    return {
      state: "failed", stage: "", done: 0, total: null, bytes: false, session: null, problems: [], warnings: [], export: null,
      error: { code: errorCode(e), message: errorText(e) },
    };
  } finally {
    ended();
  }
}
