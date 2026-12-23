import { Database, HardDrive, House, Minus, Settings, Smartphone, Square, TabletSmartphone, X, type IconNode } from "lucide";
import { api, setApi, windowControls, type Page } from "./api";
import { setLocale, t } from "./i18n";
import { androidPage } from "./pages/android";
import { backupsPage } from "./pages/backups";
import { databasePage } from "./pages/database";
import { homePage } from "./pages/home";
import { applyTheme, savedTheme, settingsPage } from "./pages/settings";
import { storagePage } from "./pages/storage";
import { h, icon, iconButton } from "./ui/dom";
import { logo } from "./ui/logo";
import "./style.css";

export interface PageHost {
  /** Hands a session to the shell, which frees it when the page is left. */
  setSession(id: number | null): void;
}

const nav: [Page, string, IconNode][] = [
  ["home", "Start", House], ["storage", "Drives and images", HardDrive], ["backups", "iPhone backups", TabletSmartphone],
  ["android", "Android", Smartphone], ["database", "Databases", Database], ["settings", "Settings", Settings],
];

export function mount(root: HTMLElement): void {
  let session: number | null = null;
  const host: PageHost = {
    setSession(id) {
      if (session !== null && session !== id) void api.closeSession(session);
      session = id;
    },
  };
  const view = h("main", { id: "main" });
  const links = nav.map(([page, text, glyph]) =>
    h("button", { type: "button", class: `nav-${page}`, onclick: () => go(page) }, icon(glyph), h("span", {}, t(text))));
  function go(page: Page, focus = true): void {
    host.setSession(null);
    links.forEach((l, i) => {
      if (nav[i]![0] === page) l.setAttribute("aria-current", "page");
      else l.removeAttribute("aria-current");
    });
    const pages: Record<Page, () => HTMLElement> = {
      home: () => homePage(go), storage: () => storagePage(host), backups: () => backupsPage(host),
      android: () => androidPage(host), database: () => databasePage(host), settings: settingsPage,
    };
    view.replaceChildren(pages[page]());
    view.scrollTop = 0;
    if (focus) view.querySelector("h1")?.focus();
  }
  root.replaceChildren(
    h("header", { class: "titlebar", "data-tauri-drag-region": true },
      h("div", { class: "brand", "data-tauri-drag-region": true }, logo(22), h("span", { "data-tauri-drag-region": true }, "OpenRescue")),
      h("div", { class: "window-controls" },
        iconButton(t("Minimize"), Minus, () => void windowControls.minimize()),
        iconButton(t("Maximize"), Square, () => void windowControls.toggleMaximize()),
        iconButton(t("Close"), X, () => void windowControls.close(), { class: "icon-btn close" }))),
    h("nav", { class: "sidebar", "aria-label": t("Main") }, ...links), view);
  go("home", false);
}

async function boot(): Promise<void> {
  // The browser preview has no native side. This branch is removed from release builds.
  if (import.meta.env.DEV && !("__TAURI_INTERNALS__" in window)) setApi((await import("./mock")).mockApi);
  setLocale("en");
  applyTheme(savedTheme());
  matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => applyTheme(savedTheme()));
  const root = document.getElementById("app");
  if (root) mount(root);
}
if (!import.meta.env.VITEST) void boot();
