import { api } from "../api";
import { t } from "../i18n";
import { button, h, header, list } from "../ui/dom";

export type Theme = "system" | "light" | "dark";
export function applyTheme(theme: Theme): void {
  if (theme === "system") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = theme;
}
export function savedTheme(): Theme {
  const v = localStorage.getItem("theme");
  return v === "light" || v === "dark" ? v : "system";
}

export function settingsPage(): HTMLElement {
  const theme = h("select", { id: "theme" }, ...([["system", "Same as Windows"], ["light", "Light"], ["dark", "Dark"]] as const)
    .map(([v, text]) => h("option", { value: v }, t(text))));
  theme.value = savedTheme();
  theme.addEventListener("change", () => { localStorage.setItem("theme", theme.value); applyTheme(theme.value as Theme); });
  return h("div", { class: "page" }, header(t("Settings"), t("OpenRescue {version}", { version: "0.1.0" })),
    h("div", { class: "stack prose" },
      h("div", { class: "field" }, h("label", { for: "theme" }, t("Appearance")), theme),
      h("h2", {}, t("Early version")),
      h("p", {}, t("This is a pre-release. It has been tested with generated test data, not yet with a wide range of real devices. Work on a disk image when the data matters.")),
      h("h2", {}, t("Privacy")),
      list([t("No account, advertising or usage tracking."), t("Files, messages and passwords stay on this computer."), t("Links open in your browser only when you choose them.")]),
      h("h2", {}, t("License")),
      h("p", {}, t("Free software under the GNU General Public License, version 3 or later. It comes with no warranty.")),
      button(t("Source code"), () => void api.openLink("https://github.com/isikkeskin1/OpenRescue"))));
}
