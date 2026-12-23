import { api, errorCode, errorText, type BackupInfo } from "../api";
import { date, t } from "../i18n";
import { button, fill, h, header, list, notice } from "../ui/dom";
import { askPassword } from "../ui/dialog";
import { runJob } from "../ui/job";
import { resultsView } from "../ui/results";
import type { PageHost } from "../main";

export function backupsPage(host: PageHost): HTMLElement {
  const content = h("div", { class: "stack" });
  const root = h("div", { class: "page" },
    header(t("iPhone and iPad backups"), t("Open a backup made by iTunes, Finder or Apple Devices and save what is inside. The backup is not changed."),
      button(t("Open backup folder"), () => void pick())),
    content);

  async function pick(): Promise<void> {
    const folder = await api.pickFolder(t("Choose a backup folder"));
    if (folder) void start(folder);
  }
  async function start(extra: string | null = null): Promise<void> {
    host.setSession(null);
    fill(content, h("p", { class: "muted" }, t("Looking for backups")));
    try {
      const found = await api.backups(extra);
      fill(content, found.length
        ? h("div", { class: "list", role: "list" }, ...found.map(row))
        : h("div", { class: "empty" }, h("h2", {}, t("No backups were found on this computer")),
          h("p", {}, t("If a backup is on another drive, choose its folder. The folder contains a file named Manifest.db.")),
          button(t("Open backup folder"), () => void pick(), "primary")),
        button(t("Refresh"), () => void start(), "quiet"));
    } catch (e) {
      fill(content, notice("error", t("Backups could not be listed"), errorText(e)), button(t("Try again"), () => void start()));
    }
  }
  function row(b: BackupInfo): HTMLElement {
    const name = b.device_name ?? t("Unnamed device");
    const facts = [b.product_type, b.os_version && `iOS ${b.os_version}`, date(b.last_backup), b.encrypted ? t("Encrypted") : t("Not encrypted"), !b.complete && t("Incomplete")];
    return h("div", { class: "list-row", role: "listitem" },
      h("div", {}, h("strong", {}, h("bdi", {}, name)), h("span", { class: "muted" }, facts.filter(Boolean).join(" · ")),
        b.problems.length ? h("span", { class: "warn-text" }, b.problems.join(" ")) : null),
      button(t("Open"), () => void openBackup(b, name), "plain", { "aria-label": t("Open {name}", { name }) }));
  }
  async function openBackup(b: BackupInfo, name: string): Promise<void> {
    let password: string | null = null;
    let reason = t("This backup is encrypted. Enter its password to open it.");
    let ask = b.encrypted;
    for (;;) {
      if (ask) {
        password = await askPassword(reason);
        if (password === null) return void start();
      }
      const area = h("div", {});
      fill(content, area);
      const s = await runJob(area, api.openBackup(b.path, password));
      password = null;
      if (s.session !== null) return opened(s.session, name, s.warnings);
      const code = errorCode(s.error);
      if (code === "wrong_password" || code === "password_required") {
        reason = code === "wrong_password" ? t("That password did not open the backup. Try again.") : reason;
        ask = true;
        continue;
      }
      fill(content, notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Opening was cancelled") : t("This backup could not be opened"), s.error?.message),
        button(t("Back"), () => void start()));
      return;
    }
  }
  function opened(session: number, name: string, warnings: string[]): void {
    host.setSession(session);
    const view = h("div", { class: "stack" }, resultsView(session));
    const tabs: [string, "files" | "messages" | "contacts" | "calls"][] = [
      [t("Files"), "files"], [t("Messages"), "messages"], [t("Contacts"), "contacts"], [t("Calls"), "calls"]];
    let records: number | null = null;
    const bar = h("div", { class: "tabs", role: "group", "aria-label": t("Contents") });
    const buttons = tabs.map(([text, id]) => h("button", { type: "button", "aria-pressed": String(id === "files"), onclick: () => void show(id) }, text));
    bar.append(...buttons);
    async function show(id: (typeof tabs)[number][1]): Promise<void> {
      buttons.forEach((b, i) => { b.setAttribute("aria-pressed", String(tabs[i]![1] === id)); b.disabled = true; });
      if (records !== null) void api.closeSession(records);
      records = null;
      if (id === "files") fill(view, resultsView(session));
      else {
        const s = await runJob(view, api.backupRecords(session, id));
        if (s.session === null) fill(view, notice("info", t("These records are not available"), s.error?.message));
        else {
          records = s.session;
          fill(view, ...(s.warnings.length ? [notice("warn", t("Worth knowing"), list(s.warnings))] : []),
            resultsView(s.session, { exportTitle: t("Save selected as a table") }));
        }
      }
      buttons.forEach((b) => { b.disabled = false; });
    }
    const check = h("div", {});
    const verify = button(t("Check backup"), () => void (async () => {
      verify.disabled = true;
      const s = await runJob(check, api.verifyBackup(session));
      verify.disabled = false;
      fill(check, s.state === "done"
        ? s.warnings.length ? notice("warn", t("Some files have problems"), list(s.warnings)) : notice("info", t("Every listed file is present and has the expected size"))
        : notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Check cancelled") : t("The check failed"), s.error?.message));
    })());
    fill(content, 
      h("div", { class: "row" }, h("h2", {}, h("bdi", {}, name)), h("div", { class: "actions" }, verify, button(t("Close backup"), () => void start(), "quiet"))),
      ...(warnings.length ? [notice("warn", t("Worth knowing"), list(warnings))] : []), check, bar, view);
  }
  void start();
  return root;
}
