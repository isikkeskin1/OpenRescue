import { api, errorText, type Page, type Plan, type Situation } from "../api";
import { t } from "../i18n";
import { button, fill, h, header, list, notice } from "../ui/dom";

const situations: [Situation, string][] = [
  ["deleted", "I deleted something important"],
  ["broken_phone", "My phone is broken"],
  ["locked_out", "I cannot access my phone"],
  ["wont_start", "My phone will not start"],
  ["lost_phone", "I lost my phone"],
  ["transfer", "I need to transfer my data"],
  ["backup", "I need to recover a backup"],
  ["computer", "I need to repair my computer"],
];
const destination: Partial<Record<Page, string>> = {
  storage: "Open drives and images", backups: "Open iPhone backups", android: "Open Android",
  database: "Open databases",
};

export function homePage(go: (page: Page) => void): HTMLElement {
  const panel = h("section", { class: "plan", "aria-live": "polite" });
  const choices = situations.map(([id, text]) =>
    h("button", { type: "button", class: "choice", "aria-pressed": "false", onclick: () => void choose(id) }, t(text)));

  async function choose(id: Situation): Promise<void> {
    choices.forEach((c, i) => c.setAttribute("aria-pressed", String(situations[i]![0] === id)));
    try {
      const plan = await api.plan(id);
      if (choices[situations.findIndex(([s]) => s === id)]!.getAttribute("aria-pressed") === "true") paint(plan);
    } catch (e) {
      fill(panel, notice("error", t("The plan could not be loaded"), errorText(e)));
    }
  }
  function paint(plan: Plan): void {
    const page = plan.page;
    fill(panel, 
      h("p", { class: "lead" }, plan.summary),
      h("h2", {}, t("Do this first")), list(plan.first),
      h("h2", {}, t("Then")),
      h("ol", {}, ...plan.steps.map((s) => h("li", {}, h("strong", {}, s.title), h("p", {}, s.detail)))),
      page && destination[page] ? button(t(destination[page]), () => go(page), "primary") : null,
      ...plan.links.map((l) => button(l.label, () => void api.openLink(l.url), "quiet")),
      h("h2", {}, t("What cannot be done")), list(plan.limits));
  }
  panel.append(h("p", { class: "muted" },
    t("Choose what happened. You will see what to do first, what can be recovered, and what cannot.")));
  return h("div", { class: "page" },
    header(t("What happened to your device?"), t("Everything runs on this computer. Nothing is uploaded.")),
    h("div", { class: "home" }, h("div", { class: "choices", role: "group", "aria-label": t("Situation") }, ...choices), panel));
}
