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

it("disables an unauthorised Android device and says why", async () => {
  $(".nav-android")!.click();
  await see("accept the USB debugging prompt");
  expect($<HTMLButtonElement>('[aria-label="Open Galaxy S24"]')!.disabled).toBe(true);
});
