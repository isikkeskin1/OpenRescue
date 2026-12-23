import { ArrowUpRight, CloudOff, FlaskConical, Scale } from "lucide";
import { api } from "../api";
import { t } from "../i18n";
import { button, group, h, header, row, rows } from "../ui/dom";
import { logo } from "../ui/logo";

export type Theme = "dark" | "light" | "system";
const themes: [Theme, string][] = [["dark", "Dark"], ["light", "Light"], ["system", "Same as Windows"]];

export function applyTheme(theme: Theme): void {
  const light = theme === "light" || (theme === "system" && matchMedia("(prefers-color-scheme: light)").matches);
  document.documentElement.dataset.theme = light ? "light" : "dark";
}
export function savedTheme(): Theme {
  const v = localStorage.getItem("theme");
  return v === "light" || v === "system" ? v : "dark";
}

export function settingsPage(): HTMLElement {
  const options = themes.map(([value, text]) => h("button", {
    type: "button", "aria-pressed": String(savedTheme() === value),
    onclick: () => {
      localStorage.setItem("theme", value);
      applyTheme(value);
      options.forEach((o, i) => o.setAttribute("aria-pressed", String(themes[i]![0] === value)));
    },
  }, t(text)));
  return h("div", { class: "page narrow" }, header(t("Settings"), ""),
    group(t("Appearance"), h("div", { class: "row" }, h("div", { class: "row-text" }, h("strong", {}, t("Theme"))),
      h("div", { class: "segment", role: "group", "aria-label": t("Theme") }, ...options))),
    group(t("About"), h("div", { class: "row" }, logo(44), h("div", { class: "row-text" }, h("strong", {}, "OpenRescue"), h("span", {}, t("Version {v}", { v: "0.1.0" }))),
      button(t("Source code"), () => void api.openLink("https://github.com/isikkeskin1/OpenRescue"), "plain", {}, ArrowUpRight)),
      rows(row(FlaskConical, t("Early version"), t("Tested with generated data, not yet with a wide range of real devices. Work on a disk image when the data matters."), null, "amber"),
        row(CloudOff, t("Private by design"), t("No account, advertising or tracking. Files, messages and passwords stay on this computer."), null, "green"),
        row(Scale, t("Free software"), t("GNU General Public License, version 3 or later. It comes with no warranty."), null, "blue"))));
}
