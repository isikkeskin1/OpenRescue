import { ArrowLeftRight, ArrowRight, Archive, ArrowUpRight, Ban, HardDrive, KeyRound, MapPin, Monitor, PowerOff, ShieldAlert, Smartphone, Trash2, TriangleAlert, UserX, type IconNode } from "lucide";
import { api, errorText, type Page, type Plan, type Situation } from "../api";
import { t } from "../i18n";
import { button, fill, h, icon, list, notice, subhead, tile } from "../ui/dom";

const situations: [Situation, string, string, IconNode, string][] = [
  ["deleted", "I deleted something important", "Photos, videos, documents", Trash2, "accent"],
  ["unreadable", "My drive looks empty", "Or Windows asks to format it", HardDrive, "teal"],
  ["broken_phone", "My phone is broken", "Cracked, wet or dead screen", Smartphone, "blue"],
  ["locked_out", "I cannot access my phone", "Forgotten passcode or account", KeyRound, "violet"],
  ["wont_start", "My phone will not start", "Stuck on a logo or restarting", PowerOff, "amber"],
  ["lost_phone", "I lost my phone", "Locate it, then get data back", MapPin, "amber"],
  ["hacked", "I was hacked", "A stolen account or ransomware", UserX, "pink"],
  ["transfer", "I need to transfer my data", "Between a phone and this PC", ArrowLeftRight, "green"],
  ["backup", "I need to recover a backup", "iTunes, Finder, Apple Devices", Archive, "violet"],
  ["computer", "I need to repair my computer", "Save files before repairing", Monitor, "blue"],
];
const destination: Partial<Record<Page, string>> = {
  storage: "Open drives and images", backups: "Open iPhone backups", android: "Open Android", database: "Open databases",
};

const PAYING = "Before you pay anyone";

export function homePage(go: (page: Page) => void): HTMLElement {
  const page = h("div", { class: "page home" });
  function start(): void {
    fill(page,
      h("header", { class: "hero" }, h("h1", { tabindex: "-1" }, t("What happened"), " ", h("span", { class: "grad" }, t("to your device?"))),
        h("p", {}, t("Free recovery, with no limits. Everything stays on this computer."))),
      h("div", { class: "situations" }, ...situations.map(([id, title, sub, glyph, tone]) =>
        h("button", { type: "button", class: "situation glass", onclick: () => void choose(id, title) },
          tile(glyph, tone), h("span", { class: "row-text" }, h("strong", {}, t(title)), h("span", {}, t(sub))), icon(ArrowRight, 16)))),
      paying());
  }
  function paying(): HTMLElement {
    return h("button", { type: "button", class: "situation glass paying", onclick: () => void choose("before_paying", PAYING) },
      tile(ShieldAlert, "amber"), h("span", { class: "row-text" }, h("strong", {}, t(PAYING)),
        h("span", {}, t("What recovery websites cannot really do, and how to spot a scam"))), icon(ArrowRight, 16));
  }
  async function choose(id: Situation, title: string): Promise<void> {
    try {
      paint(await api.plan(id), t(title));
    } catch (e) {
      fill(page, subhead(t(title), "", start), notice("error", t("The plan could not be loaded"), errorText(e)));
    }
    page.querySelector("h1")?.focus();
  }
  function paint(plan: Plan, title: string): void {
    const target = plan.page;
    fill(page, subhead(title, "", start),
      h("p", { class: "lead" }, plan.summary),
      h("div", { class: "plan" },
        h("section", { class: "glass pad" }, h("h2", {}, t("What to do")),
          h("ol", { class: "steps" }, ...plan.steps.map((s) => h("li", {}, h("strong", {}, s.title), h("p", {}, s.detail)))),
          h("div", { class: "actions wrap" },
            target && destination[target] && button(t(destination[target]), () => go(target), "primary"),
            ...plan.links.map((l) => button(l.label, () => void api.openLink(l.url), "plain", {}, ArrowUpRight)))),
        h("div", { class: "side" },
          h("section", { class: "glass pad first" }, h("h2", {}, icon(ShieldAlert), t("Do this first")), list(plan.first)),
          plan.signs.length > 0 && h("section", { class: "glass pad first" }, h("h2", {}, icon(TriangleAlert), t("Signs of a scam")), list(plan.signs)),
          h("section", { class: "glass pad" }, h("h2", {}, icon(Ban), t("What cannot be done")), list(plan.limits)))),
      plan.situation !== "before_paying" && paying());
  }
  start();
  return page;
}
