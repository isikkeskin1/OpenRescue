import axe from "axe-core";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { setApi, type Api } from "../src/api";
import { t, addLocale, setLocale } from "../src/i18n";
import { mount } from "../src/main";
import { items, mockApi } from "../src/mock";

let api: Api;
const $ = <T extends HTMLElement = HTMLElement>(s: string) => document.querySelector<T>(s);
const button = (text: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === text)!;
const see = (text: string) => vi.waitFor(() => expect(document.body.textContent).toContain(text), { timeout: 4000 });

beforeEach(() => {
  document.body.innerHTML = '<div id="app"></div>';
  api = { ...mockApi };
  setApi(api);
  setLocale("en");
  mount($("#app")!);
});
async function openResults(): Promise<void> {
  $(".nav-storage")!.click();
  await see("CAMERA");
  $('[aria-label="Choose CAMERA (E:)"]')!.click();
  await see("How to look");
  button("Start scan").click();
  await see("5,000 items");
}

describe("shell", () => {
  it.each(["home", "storage", "backups", "android", "database", "settings"])("%s has no accessibility violations", async (page) => {
    $(`.nav-${page}`)!.click();
    await new Promise((r) => setTimeout(r, 30));
    const r = await axe.run(document.body, { rules: { "color-contrast": { enabled: false }, region: { enabled: false } } });
    expect(r.violations.map((v) => `${v.id}: ${v.nodes[0]?.html}`)).toEqual([]);
  });
  it("shows a plan and leads to the matching page", async () => {
    $(".situation")!.click();
    await see("Do this first");
    button("Open drives and images").click();
    await see("Stop using the drive");
  });
  it("warns about scams, from the start page and from every plan", async () => {
    button("Before you pay anyoneWhat recovery websites cannot really do, and how to spot a scam").click();
    await see("Signs of a scam");
    expect($(".paying")).toBeNull();
    $(".nav-home")!.click();
    $(".situation")!.click();
    await see("Do this first");
    expect(document.body.textContent).not.toContain("Signs of a scam");
    $(".paying")!.click();
    await see("Signs of a scam");
  });
  it("falls back to English for missing translations", () => {
    addLocale("xx", { Start: "Begin {n}" });
    setLocale("xx");
    expect(t("Start", { n: 2 })).toBe("Begin 2");
    expect(t("Settings")).toBe("Settings");
  });
});

describe("storage", () => {
  it("shows no stray null when optional sections are absent", async () => {
    $(".nav-storage")!.click();
    await see("CAMERA");
    $('[aria-label="Choose CAMERA (E:)"]')!.click();
    await see("How to look");
    expect($("main")!.textContent).not.toMatch(/null|undefined/);
  });
  it("explains missing administrator rights", async () => {
    $(".nav-storage")!.click();
    await see("Windows (C:)");
    $('[aria-label="Choose Windows (C:)"]')!.click();
    await see("Run as administrator");
  });
  it("looks for lost partitions on whole disks only", async () => {
    const spy = vi.spyOn(api, "scan");
    $(".nav-storage")!.click();
    await see("Example USB Disk");
    $('[aria-label="Choose CAMERA (E:)"]')!.click();
    await see("How to look");
    expect($("#m-lost")).toBeNull();
    $(".nav-storage")!.click();
    await see("Example USB Disk");
    $('[aria-label="Choose disk 1, Example USB Disk"]')!.click();
    await see("Look for lost partitions");
    const box = $<HTMLInputElement>("#m-lost")!;
    box.checked = true;
    const [everything, first] = document.querySelectorAll<HTMLInputElement>('input[name="part"]');
    first!.checked = true;
    first!.dispatchEvent(new Event("change"));
    expect(box.disabled).toBe(true);
    everything!.checked = true;
    everything!.dispatchEvent(new Event("change"));
    button("Start scan").click();
    await see("5,000 items");
    expect(spy).toHaveBeenCalledWith({ kind: "disk", number: 1 }, null, true, false, false, true);
  });
  it("will not scan with no method chosen", async () => {
    $(".nav-storage")!.click();
    await see("CAMERA");
    $('[aria-label="Choose CAMERA (E:)"]')!.click();
    await see("How to look");
    const box = $<HTMLInputElement>("#m-undelete")!;
    box.checked = false;
    box.dispatchEvent(new Event("change"));
    expect(button("Start scan").disabled).toBe(true);
  });
  it("never turns a recovered name into markup", async () => {
    await openResults();
    expect(document.body.textContent).toContain("<img src=x");
    expect($(".cell-name img")).toBeNull();
  });
  it("renders only visible rows, filters, and exports the selection", async () => {
    await openResults();
    expect(document.querySelectorAll(".canvas .grid-row").length).toBeLessThan(60);
    const search = $<HTMLInputElement>('input[type="search"]')!;
    search.value = "IMG_0042";
    search.dispatchEvent(new Event("input"));
    await see("1 of 5,000 items");
    const spy = vi.spyOn(api, "exportItems");
    $('[aria-label="Select all matching items"]')!.dispatchEvent(new Event("change"));
    await see("1 selected");
    button("Save selected").click();
    await see("Saved and verified 1 items");
    expect(spy).toHaveBeenCalledWith(1, ["42"], "D:\\Recovered");
    expect(items[42]!.name).toBe("IMG_0042.jpg");
  });
  it("offers a gallery that can be moved through with the arrow keys", async () => {
    await openResults();
    $('[aria-label="Gallery"]')!.click();
    expect(document.querySelectorAll(".canvas .card").length).toBeGreaterThan(4);
    const grid = $('[role="grid"]')!;
    grid.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
    grid.dispatchEvent(new KeyboardEvent("keydown", { key: " ", bubbles: true }));
    await see("1 selected");
  });
  it("frees the session when leaving", async () => {
    await openResults();
    const spy = vi.spyOn(api, "closeSession");
    $(".nav-home")!.click();
    expect(spy).toHaveBeenCalledWith(1);
  });
  it("counts only what the search shows, and keeps the rest of the selection", async () => {
    await openResults();
    const all = $<HTMLInputElement>('[aria-label="Select all matching items"]')!;
    const find = async (text: string, expected: string) => {
      const search = $<HTMLInputElement>('input[type="search"]')!;
      search.value = text;
      search.dispatchEvent(new Event("input"));
      await see(expected);
    };
    await find("IMG_0042", "1 of 5,000 items");
    all.dispatchEvent(new Event("change"));
    await see("1 selected");
    expect(all.checked).toBe(true);
    await find("IMG_004", "10 of 5,000 items");
    await vi.waitFor(() => expect([all.checked, all.indeterminate]).toEqual([false, true]));
    await find("IMG_0050", "1 of 5,000 items");
    await see("1 selected, 1 not in this list");
    all.dispatchEvent(new Event("change"));
    await see("2 selected, 1 not in this list");
    all.dispatchEvent(new Event("change"));
    await see("1 selected, 1 not in this list");
  });
  it("squeezes lists that are taller than a browser can lay out", async () => {
    const page = await api.query(1, { search: "", category: null, state: null, sort: "name", desc: false, offset: 0, limit: 200 });
    api.query = async () => ({ ...page, matched: 1_000_000, total: 1_000_000 });
    $(".nav-storage")!.click();
    await see("CAMERA");
    $('[aria-label="Choose CAMERA (E:)"]')!.click();
    await see("How to look");
    button("Start scan").click();
    await see("1,000,000 items");
    expect(parseInt($(".spacer")!.style.height)).toBe(15_000_000);
    $('[role="grid"]')!.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true }));
    expect($('[role="grid"]')!.getAttribute("aria-activedescendant")).toBe("r1-999999");
  });
  it("does not call damaged files fine", async () => {
    api.exportItems = async () => 77;
    const job = api.job;
    api.job = async (id) => id !== 77 ? job(id) : {
      state: "done", stage: "", done: 1, total: 1, bytes: false, error: null, session: null, problems: [], warnings: [],
      export: { saved: 1, dest: "D:\\", failed: [], problems: [{ name: "a.jpg", reason: "Only part of this file could be recovered." }] },
    };
    await openResults();
    $('[aria-label="Select all matching items"]')!.dispatchEvent(new Event("change"));
    await see("5,000 selected");
    button("Save selected").click();
    await see("Only part of this file could be recovered.");
    expect(document.body.textContent).not.toContain("Saved and verified");
  });
  it("saves nothing into a refused folder", async () => {
    await openResults();
    api.checkSaving = () => Promise.reject({ code: "destination", message: "It is on the storage being recovered." });
    const spy = vi.spyOn(api, "exportItems");
    $('[aria-label="Select all matching items"]')!.dispatchEvent(new Event("change"));
    await see("5,000 selected");
    button("Save selected").click();
    await see("It is on the storage being recovered.");
    expect(spy).not.toHaveBeenCalled();
  });
  it("asks before leaving a running scan, and stops it", async () => {
    let state: "running" | "cancelled" = "running";
    api.scan = async () => 88;
    api.cancel = vi.fn(async () => { state = "cancelled"; });
    api.job = async () => ({ state, stage: "Reading", done: 1, total: 9, bytes: true, error: null, session: null, problems: [], warnings: [], export: null });
    $(".nav-storage")!.click();
    await see("CAMERA");
    $('[aria-label="Choose CAMERA (E:)"]')!.click();
    await see("How to look");
    button("Start scan").click();
    await see("Reading");
    $(".nav-home")!.click();
    await see("Stop what is running?");
    button("Keep going").click();
    await vi.waitFor(() => expect($("dialog")).toBeNull());
    expect(api.cancel).not.toHaveBeenCalled();
    $(".nav-home")!.click();
    await see("Stop what is running?");
    button("Stop and leave").click();
    await see("What happened");
    expect(api.cancel).toHaveBeenCalledWith(88);
    await new Promise((r) => setTimeout(r, 300));
  });
  it("lets a drive be chosen that Windows cannot read", async () => {
    $(".nav-storage")!.click();
    await see("may still be scanned");
    expect($<HTMLButtonElement>('[aria-label="Choose F:\\\\"]')!.disabled).toBe(false);
  });
  it("reports failures from a job", async () => {
    api.scan = () => Promise.reject({ code: "io", message: "The drive was removed." });
    $(".nav-storage")!.click();
    await see("CAMERA");
    $('[aria-label="Choose CAMERA (E:)"]')!.click();
    await see("How to look");
    button("Start scan").click();
    await see("The drive was removed.");
  });
});

it("asks again after a wrong backup password", async () => {
  $(".nav-backups")!.click();
  await see("Test iPhone");
  $('[aria-label="Open Test iPhone"]')!.click();
  const submit = async (value: string) => {
    await vi.waitFor(() => expect($("dialog input")).not.toBeNull(), { timeout: 4000 });
    $<HTMLInputElement>("dialog input")!.value = value;
    $("dialog form")!.dispatchEvent(new Event("submit"));
    $<HTMLDialogElement>("dialog")!.close();
  };
  await submit("nope");
  await see("That password did not open the backup");
  await submit("test");
  await see("Check backup");
});

it("frees records when the page is left", async () => {
  api.openBackup = async () => 90;
  api.backupRecords = async () => 91;
  const job = api.job;
  api.job = async (id) => id < 90 ? job(id) : {
    state: "done", stage: "", done: 1, total: 1, bytes: false, error: null, session: id, problems: [], warnings: [], export: null,
  };
  api.backups = async () => [{ path: "b", device_name: "Phone", product_type: null, os_version: null, last_backup: null, encrypted: false, complete: true, problems: [] }];
  const closed = vi.spyOn(api, "closeSession");
  $(".nav-backups")!.click();
  await see("Phone");
  $('[aria-label="Open Phone"]')!.click();
  await see("Check backup");
  button("Messages").click();
  await see("Save as a table");
  $(".nav-home")!.click();
  expect(closed.mock.calls.flat().sort()).toEqual([90, 91]);
});

it("disables an unauthorised Android device and says why", async () => {
  $(".nav-android")!.click();
  await see("accept the USB debugging prompt");
  expect($<HTMLButtonElement>('[aria-label="Open Galaxy S24"]')!.disabled).toBe(true);
});
