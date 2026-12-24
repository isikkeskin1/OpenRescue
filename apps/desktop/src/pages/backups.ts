import { FolderOpen, Lock, RefreshCw, ShieldCheck, TabletSmartphone } from "lucide";
import { api, errorCode, errorText, type BackupInfo, type RecordKind } from "../api";
import { date, t } from "../i18n";
import { button, empty, fill, group, h, header, iconButton, limits, list, loading, notice, row, rows, subhead } from "../ui/dom";
import { askPassword } from "../ui/dialog";
import { runJob } from "../ui/job";
import { leaving } from "../ui/leave";
import { resultsView } from "../ui/results";
import type { PageHost } from "../main";

export function backupsPage(host: PageHost): HTMLElement {
  const page = h("div", { class: "page" });

  async function pick(): Promise<void> {
    const folder = await api.pickFolder(t("Choose a backup folder"));
    if (folder) void start(folder);
  }
  async function start(extra: string | null = null): Promise<void> {
    host.free();
    const content = h("div", { class: "stack" }, loading(t("Looking for backups")));
    fill(page, header(t("iPhone and iPad backups"), t("Open a backup and save what is inside. The backup is not changed."),
      iconButton(t("Refresh"), RefreshCw, () => void start()), button(t("Open backup folder"), () => void pick(), "plain", {}, FolderOpen)), content);
    try {
      const found = await api.backups(extra);
      fill(content, found.length ? group(t("On this computer"), rows(...found.map(backup)))
        : empty(TabletSmartphone, t("No backups were found on this computer"), t("If a backup is on another drive, choose its folder. It contains a file named Manifest.db."),
          button(t("Open backup folder"), () => void pick(), "primary")));
    } catch (e) {
      fill(content, notice("error", t("Backups could not be listed"), errorText(e)), button(t("Try again"), () => void start()));
    }
  }
  function backup(b: BackupInfo): HTMLElement {
    const name = b.device_name ?? t("Unnamed device");
    const facts = [b.product_type, b.os_version && `iOS ${b.os_version}`, date(b.last_backup)].filter(Boolean).join(" · ");
    const el = row(TabletSmartphone, name, h("span", {}, facts, b.problems.length > 0 && h("span", { class: "warn-text" }, ` ${b.problems.join(" ")}`)), null, "accent");
    if (b.complete === false) el.append(h("span", { class: "pill medium" }, t("Incomplete")));
    if (b.encrypted) el.append(h("span", { class: "pill" }, t("Encrypted")));
    el.append(button(t("Open"), () => void openBackup(b, name), "plain", { "aria-label": t("Open {name}", { name }) }, b.encrypted ? Lock : undefined));
    return el;
  }
  async function openBackup(b: BackupInfo, name: string): Promise<void> {
    let password: string | null = null;
    let reason = t("This backup is encrypted. Enter its password to open it.");
    let ask = b.encrypted === true;
    for (;;) {
      if (ask) {
        password = await askPassword(reason);
        if (password === null) return void start();
      }
      const area = h("div", { class: "center" });
      fill(page, subhead(name, t("Opening the backup"), () => void start()), area);
      const s = await runJob(area, api.openBackup(b.path, password));
      password = null;
      if (!area.isConnected) {
        if (s.session !== null) void api.closeSession(s.session);
        return;
      }
      if (s.session !== null) return opened(s.session, name, s.warnings);
      const code = errorCode(s.error);
      if (code === "wrong_password" || code === "password_required") {
        if (code === "wrong_password") reason = t("That password did not open the backup. Try again.");
        ask = true;
        continue;
      }
      fill(area, notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Opening was cancelled") : t("This backup could not be opened"), s.error?.message));
      return;
    }
  }
  function opened(session: number, name: string, warnings: string[]): void {
    host.keep(session);
    const view = h("div", { class: "stack" }, resultsView(session));
    const tabs: [string, "files" | RecordKind][] = [
      [t("Files"), "files"], [t("Messages"), "messages"], [t("WhatsApp"), "whatsapp"], [t("Deleted messages"), "deleted_messages"], [t("Contacts"), "contacts"], [t("Calls"), "calls"], [t("Notes"), "notes"]];
    let records: number | null = null;
    const buttons = tabs.map(([text, id]) => h("button", { type: "button", "aria-pressed": String(id === "files"), onclick: () => leaving(() => void show(id)) }, text));
    async function show(id: (typeof tabs)[number][1]): Promise<void> {
      buttons.forEach((b, i) => { b.setAttribute("aria-pressed", String(tabs[i]![1] === id)); b.disabled = true; });
      if (records !== null) host.free(records);
      records = null;
      if (id === "files") fill(view, resultsView(session));
      else {
        const s = await runJob(view, api.backupRecords(session, id));
        if (!view.isConnected) {
          if (s.session !== null) void api.closeSession(s.session);
          return;
        }
        if (s.session === null) fill(view, notice("info", t("These records are not available"), s.error?.message));
        else {
          records = s.session;
          host.keep(records);
          fill(view, limits(t("Worth knowing"), s.warnings), resultsView(s.session, { exportTitle: t("Save as a table") }));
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
    })(), "plain", {}, ShieldCheck);
    fill(page, subhead(name, "", () => void start(), h("div", { class: "segment", role: "group", "aria-label": t("Contents") }, ...buttons), verify),
      limits(t("Worth knowing"), warnings), check, view);
  }
  void start();
  return page;
}
