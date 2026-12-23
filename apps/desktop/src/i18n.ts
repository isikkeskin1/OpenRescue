/**
 * The English text is the key. A locale supplies a dictionary; anything
 * missing falls back to English, so a partial translation never breaks the UI.
 */
type Dictionary = Record<string, string>;
const dictionaries: Record<string, Dictionary> = {};
let locale = "en";

export function addLocale(code: string, dictionary: Dictionary): void {
  dictionaries[code] = dictionary;
}
export function setLocale(code: string): void {
  locale = code;
  document.documentElement.lang = code;
}
export function t(text: string, values: Record<string, string | number> = {}): string {
  const found = dictionaries[locale]?.[text] ?? text;
  return found.replace(/\{(\w+)\}/g, (whole, key: string) => String(values[key] ?? whole));
}

const units = ["B", "KB", "MB", "GB", "TB", "PB"];
export function bytes(n: number | null): string {
  if (n === null) return "";
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return `${n.toLocaleString(locale, { maximumFractionDigits: i && n < 100 ? 1 : 0 })} ${units[i]}`;
}
export function count(n: number): string {
  return n.toLocaleString(locale);
}
export function date(seconds: number | null, time = true): string {
  if (seconds === null) return "";
  const d = new Date(seconds * 1000);
  return Number.isNaN(d.getTime()) ? "" :
    d.toLocaleString(locale, { year: "numeric", month: "short", day: "numeric", ...(time && { hour: "2-digit", minute: "2-digit" }) });
}
