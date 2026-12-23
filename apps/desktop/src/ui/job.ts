import { api, errorText, type JobStatus } from "../api";
import { bytes, count, t } from "../i18n";
import { button, fill, h } from "./dom";

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Shows real progress for a native job and resolves when it ends. */
export async function runJob(host: HTMLElement, start: Promise<number>): Promise<JobStatus> {
  const stage = h("strong", {}, t("Starting"));
  const amount = h("span", { class: "muted num" });
  const bar = h("progress", { "aria-label": t("Progress") });
  let id: number | null = null;
  const stop = button(t("Cancel"), () => {
    stop.disabled = true;
    stop.textContent = t("Cancelling");
    if (id !== null) void api.cancel(id);
  });
  fill(host, 
    h("section", { class: "job", "aria-live": "polite" }, h("div", { class: "row" }, stage, amount), bar, stop));
  try {
    id = await start;
    for (;;) {
      const s = await api.job(id);
      if (s.state !== "running") {
        fill(host);
        return s;
      }
      stage.textContent = s.stage;
      const show = s.bytes ? bytes : count;
      if (s.total) {
        bar.max = s.total;
        bar.value = Math.min(s.done, s.total);
        amount.textContent = t("{done} of {total}", { done: show(s.done), total: show(s.total) });
      } else {
        // No total is known, so the bar stays indeterminate.
        bar.removeAttribute("value");
        amount.textContent = s.done ? show(s.done) : "";
      }
      await wait(200);
    }
  } catch (e) {
    fill(host);
    return {
      state: "failed", stage: "", done: 0, total: null, bytes: false, session: null, warnings: [], export: null,
      error: { code: "", message: errorText(e) },
    };
  }
}
