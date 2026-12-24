import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open, save } from "@tauri-apps/plugin-dialog";

export type Situation =
  | "deleted" | "broken_phone" | "locked_out" | "wont_start"
  | "lost_phone" | "transfer" | "backup" | "computer"
  | "unreadable" | "hacked" | "before_paying";
export type Page = "home" | "storage" | "backups" | "android" | "database" | "settings";

export interface Step { title: string; detail: string }
export interface Plan {
  situation: Situation;
  summary: string;
  first: string[];
  /** Signs of a dishonest offer. */
  signs: string[];
  steps: Step[];
  limits: string[];
  page: Page | null;
  links: { label: string; url: string }[];
}

export interface Volume {
  root: string; label: string; filesystem: string; kind: string; total: number | null; free: number | null;
}
export type Target = { kind: "image"; path: string } | { kind: "volume"; root: string } | { kind: "disk"; number: number };
export interface Disk { number: number; model: string; total: number | null; letters: string[] }
export type RecordKind = "messages" | "contacts" | "calls" | "notes" | "whatsapp" | "deleted_messages";
export interface Partition {
  index: number; start: number; len: number; kind: string; name: string; fs: string | null;
}
export interface StorageInfo { size: number; scheme: string; partitions: Partition[]; warnings: string[] }

export interface Item {
  id: string; name: string; path: string | null; size: number | null; modified: number | null;
  category: string; state: string; integrity: string; confidence: string;
  method: string; notes: string[]; exportable: boolean;
}
export type SortKey = "name" | "size" | "modified" | "state" | "confidence";
export interface Query {
  search: string; category: string | null; state: string | null;
  sort: SortKey; desc: boolean; offset: number; limit: number;
}
export interface ResultPage {
  total: number; matched: number; items: Item[];
  categories: [string, number][]; states: [string, number][];
}
export type Preview =
  | { kind: "image"; mime: string; data: string }
  | { kind: "text"; text: string }
  | { kind: "fields"; fields: [string, string][] }
  | { kind: "none"; reason: string };

export interface Failed { name: string; reason: string }
export interface JobStatus {
  state: "running" | "done" | "failed" | "cancelled";
  stage: string; done: number; total: number | null; bytes: boolean;
  error: { code: string; message: string } | null;
  session: number | null;
  /** Things that did not work. Always shown in full view. */
  problems: string[];
  warnings: string[];
  export: { saved: number; dest: string; failed: Failed[]; problems: Failed[] } | null;
}
export interface BackupInfo {
  path: string; device_name: string | null; product_type: string | null; os_version: string | null;
  last_backup: number | null; encrypted: boolean | null; complete: boolean | null; problems: string[];
}
export interface AdbDevice { id: string; model: string; state: string; hint: string; ready: boolean }
export interface AdbStatus { server: boolean; adb_path: string | null; devices: AdbDevice[] }
export interface AdbDetails { rows: [string, string][] }
export interface RemoteEntry { name: string; path: string; dir: boolean; size: number; modified: number }

export interface Api {
  plan(situation: Situation): Promise<Plan>;
  openLink(url: string): Promise<void>;
  revealFolder(path: string): Promise<void>;
  volumes(): Promise<Volume[]>;
  disks(): Promise<Disk[]>;
  inspect(target: Target): Promise<StorageInfo>;
  scan(target: Target, partition: number | null, undelete: boolean, carve: boolean, existing: boolean, lost: boolean): Promise<number>;
  createImage(target: Target, out: string): Promise<number>;
  job(id: number): Promise<JobStatus>;
  cancel(id: number): Promise<void>;
  query(session: number, query: Query): Promise<ResultPage>;
  matchIds(session: number, query: Query): Promise<string[]>;
  preview(session: number, id: string): Promise<Preview>;
  /** Rejects when the folder is refused; text is a warning about it. */
  checkSaving(session: number | null, target: Target | null, dest: string): Promise<string | null>;
  exportItems(session: number, ids: string[], dest: string): Promise<number>;
  closeSession(session: number): Promise<void>;
  backups(extra: string | null): Promise<BackupInfo[]>;
  openBackup(path: string, password: string | null): Promise<number>;
  backupRecords(session: number, kind: RecordKind): Promise<number>;
  verifyBackup(session: number): Promise<number>;
  openDatabase(path: string): Promise<number>;
  adbStatus(): Promise<AdbStatus>;
  adbStart(): Promise<void>;
  adbDetails(device: string): Promise<AdbDetails>;
  adbList(device: string, path: string): Promise<RemoteEntry[]>;
  adbPull(device: string, paths: string[], dest: string): Promise<number>;
  adbPush(device: string, files: string[], remoteDir: string): Promise<number>;
  pickFile(title: string, extensions?: string[]): Promise<string | null>;
  pickFiles(title: string): Promise<string[]>;
  pickFolder(title: string): Promise<string | null>;
  pickSave(title: string, name: string): Promise<string | null>;
}

const native: Api = {
  plan: (situation) => invoke("plan", { situation }),
  openLink: (url) => invoke("open_link", { url }),
  revealFolder: (path) => invoke("reveal_folder", { path }),
  volumes: () => invoke("volumes"),
  disks: () => invoke("disks"),
  inspect: (target) => invoke("inspect", { target }),
  scan: (target, partition, undelete, carve, existing, lost) =>
    invoke("scan", { target, partition, undelete, carve, existing, lost }),
  createImage: (target, out) => invoke("create_image", { target, out }),
  job: (id) => invoke("job", { id }),
  cancel: (id) => invoke("cancel", { id }),
  query: (session, query) => invoke("query", { session, query }),
  matchIds: (session, query) => invoke("match_ids", { session, query }),
  preview: (session, id) => invoke("preview", { session, id }),
  checkSaving: (session, target, dest) => invoke("check_saving", { session, target, dest }),
  exportItems: (session, ids, dest) => invoke("export_items", { session, ids, dest }),
  closeSession: (session) => invoke("close_session", { session }),
  backups: (extra) => invoke("backups", { extra }),
  openBackup: (path, password) => invoke("open_backup", { path, password }),
  backupRecords: (session, kind) => invoke("backup_records", { session, kind }),
  verifyBackup: (session) => invoke("verify_backup", { session }),
  openDatabase: (path) => invoke("open_database", { path }),
  adbStatus: () => invoke("adb_status"),
  adbStart: () => invoke("adb_start"),
  adbDetails: (device) => invoke("adb_details", { device }),
  adbList: (device, path) => invoke("adb_list", { device, path }),
  adbPull: (device, paths, dest) => invoke("adb_pull", { device, paths, dest }),
  adbPush: (device, files, remoteDir) => invoke("adb_push", { device, files, remoteDir }),
  pickFile: (title, extensions) =>
    open({ title, filters: extensions ? [{ name: title, extensions }, { name: "*", extensions: ["*"] }] : [] }),
  pickFiles: async (title) => (await open({ title, multiple: true })) ?? [],
  pickFolder: (title) => open({ title, directory: true }),
  pickSave: (title, name) => save({ title, defaultPath: name }),
};

export let api: Api = native;
/** Used by tests and by the browser preview, which has no native side. */
export function setApi(replacement: Api): void {
  api = replacement;
}

/** Native errors arrive as `{ code, message }`; anything else is shown as is. */
export function errorText(e: unknown): string {
  if (typeof e === "object" && e && "message" in e) return String(e.message);
  return String(e);
}
export function errorCode(e: unknown): string {
  return typeof e === "object" && e && "code" in e ? String(e.code) : "";
}

/** The window draws its own title bar. In a browser these do nothing. */
const inApp = () => "__TAURI_INTERNALS__" in window;
export const windowControls = {
  minimize: async () => { if (inApp()) await getCurrentWindow().minimize(); },
  toggleMaximize: async () => { if (inApp()) await getCurrentWindow().toggleMaximize(); },
  close: async () => { if (inApp()) await getCurrentWindow().close(); },
};
