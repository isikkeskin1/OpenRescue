/** Development stand-in for the native side. Never included in a release build. */
import type { Api, Item, JobStatus, Query } from "./api";

const states = ["deleted", "existing", "carved"];
const conf = ["low", "medium", "high", "verified"];
export const items: Item[] = Array.from({ length: 5000 }, (_, i) => ({
  id: String(i), name: i === 3 ? "<img src=x onerror=alert(1)>.jpg" : `IMG_${String(i).padStart(4, "0")}.${i % 4 ? "jpg" : "mp4"}`,
  path: `/DCIM/100APPLE/IMG_${i}`, size: 48_000 + i * 7919, modified: 1_760_000_000 + i * 3600,
  category: i % 4 ? "Photos" : "Videos", state: states[i % 3]!, integrity: i % 5 ? "valid" : "partial", confidence: conf[i % 4]!,
  method: "exFAT directory entry", notes: ["The file is assumed to be stored in one piece."], exportable: true,
}));
const done = (extra: Partial<JobStatus> = {}): JobStatus => ({
  state: "done", stage: "Scanning", done: 0, total: 1, bytes: true, error: null, session: null, problems: [], warnings: [], export: null, ...extra,
});
const jobs = new Map<number, { polls: number; end: JobStatus }>();
let next = 1;
const job = (end: JobStatus, polls = 3): Promise<number> => { jobs.set(next, { polls, end }); return Promise.resolve(next++); };
const match = (q: Query) => items.filter((i) => i.name.toLowerCase().includes(q.search.toLowerCase())
  && (!q.category || i.category === q.category) && (!q.state || i.state === q.state));

export const mockApi: Api = {
  plan: async (situation) => ({
    situation, summary: "Deleted files can often be recovered if the space has not been reused.",
    first: ["Stop using the device or drive.", "Do not install recovery software on it."],
    steps: [{ title: "Check the obvious places", detail: "Look in the Recycle Bin and in Recently Deleted." }, { title: "Scan the drive", detail: "Choose the drive or card the files were on." }],
    limits: ["Files deleted from an SSD are usually erased by the drive itself."], page: "storage", links: [], signs: situation === "before_paying" ? ["It guarantees success before anyone has looked at your device."] : [],
  }),
  openLink: async () => {}, revealFolder: async () => {},
  volumes: async () => [
    { root: "C:\\", label: "Windows", filesystem: "NTFS", kind: "fixed", total: 1e12, free: 2e11 },
    { root: "E:\\", label: "CAMERA", filesystem: "exFAT", kind: "removable", total: 64e9, free: 20e9 },
    { root: "F:\\", label: "", filesystem: "", kind: "removable", total: null, free: null }],
  disks: async () => [
    { number: 0, model: "Example SSD 1TB", total: 1e12, letters: ["C:"] },
    { number: 1, model: "Example USB Disk", total: 64e9, letters: [] }],
  inspect: async (t) => {
    if (t.kind === "volume" && t.root === "C:\\") throw { code: "permission", message: "Windows did not allow direct access to this drive." };
    return { size: 64e9, scheme: "mbr", warnings: [], partitions: [{ index: 1, start: 0, len: 63e9, kind: "exFAT", name: "CAMERA", fs: "exFAT" }] };
  },
  scan: () => job(done({ session: 1, warnings: ["Fragmented deleted files may be incomplete."] })),
  createImage: () => job(done()),
  job: async (id) => {
    const j = jobs.get(id)!;
    return j.polls-- > 0 ? { ...j.end, state: "running", session: null, export: null, done: (4 - j.polls) * 1e9, total: 5e9 } : j.end;
  },
  cancel: async (id) => { const j = jobs.get(id); if (j) { j.polls = 0; j.end = done({ state: "cancelled" }); } },
  query: async (_s, q) => {
    const m = match(q);
    m.sort((a, b) => ((a[q.sort] ?? 0) < (b[q.sort] ?? 0) ? -1 : 1) * (q.desc ? -1 : 1));
    return { total: items.length, matched: m.length, items: m.slice(q.offset, q.offset + q.limit), categories: [["Photos", 3750], ["Videos", 1250]], states: states.map((s) => [s, 1666]) };
  },
  matchIds: async (_s, q) => match(q).map((i) => i.id),
  preview: async (_s, id) => {
    const n = Number(id);
    if (n % 4 === 0) return { kind: "none", reason: "No preview for this type of file." };
    const hue = (n * 47) % 360;
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 300"><defs><linearGradient id="g" x2="0" y2="1"><stop stop-color="hsl(${hue} 60% 62%)"/><stop offset="1" stop-color="hsl(${(hue + 50) % 360} 65% 78%)"/></linearGradient></defs><rect width="400" height="300" fill="url(#g)"/><circle cx="${80 + (n * 31) % 240}" cy="90" r="32" fill="#fff" opacity=".85"/><path d="M0 300V210L${90 + n % 60} 130 190 220 ${270 + n % 50} 150 400 240V300Z" fill="hsl(${hue} 40% 26%)"/></svg>`;
    return { kind: "image", mime: "image/svg+xml", data: btoa(svg) };
  },
  checkSaving: async () => null,
  exportItems: (_s, ids, dest) => job(done({ export: { saved: ids.length, dest, failed: [], problems: [] } })),
  closeSession: async () => {},
  backups: async () => [{ path: "b", device_name: "Test iPhone", product_type: "iPhone14,5", os_version: "18.1", last_backup: 1_764_000_000, encrypted: true, complete: true, problems: [] }],
  openBackup: (_p, password) => job(password === "test" ? done({ session: 2 }) : done({ state: "failed", error: { code: "wrong_password", message: "Wrong password." } })),
  backupRecords: () => job(done({ session: 3 })), verifyBackup: () => job(done()), openDatabase: () => job(done({ session: 4 })),
  adbStatus: async () => ({ server: true, adb_path: null, devices: [
    { id: "a", model: "Pixel 9", state: "device", hint: "Ready", ready: true },
    { id: "b", model: "Galaxy S24", state: "unauthorized", hint: "Unlock the phone and accept the USB debugging prompt.", ready: false }] }),
  adbStart: async () => {}, adbDetails: async () => ({ rows: [["Battery", "81%"]] }),
  adbList: async (_d, path) => [{ name: "DCIM", path: `${path}/DCIM`, dir: true, size: 0, modified: 1_760_000_000 }, { name: "notes.pdf", path: `${path}/notes.pdf`, dir: false, size: 91_000, modified: 1_760_000_000 }],
  adbPull: () => job(done({ export: { saved: 1, dest: "", failed: [], problems: [] } })), adbPush: () => job(done({ export: { saved: 1, dest: "", failed: [], problems: [] } })),
  pickFile: async () => "C:\\card.img", pickFiles: async () => ["C:\\a.txt"], pickFolder: async () => "D:\\Recovered", pickSave: async () => "D:\\recovery.img",
};
