// Localization over the repository catalog (localization/catalog.json).

export const LANGUAGE_NAMES = [
  "简体中文",
  "English",
  "Русский",
  "繁體中文",
  "日本語",
  "한국어",
  "Deutsch",
  "Français",
  "Español",
  "Português (Brasil)",
  "Türkçe",
  "עברית",
];

export interface LocalizationCatalog {
  languages: string[];
  strings: Record<string, Record<string, string>>;
}

/** Catalog index -> value stored in `config.ini` (10 means "system"). */
export function languageValue(index: number): number {
  return index < 10 ? index : index + 1;
}

/** Stored setting -> catalog index, or -1 for "follow system". */
export function languageIndexFromSetting(setting: number): number {
  return setting === 10 ? -1 : setting > 10 ? setting - 1 : setting;
}

export function systemLanguage(preferred?: string[]): string {
  const tags = (
    preferred ?? (navigator.languages || [navigator.language || "en"])
  ).map((tag) => String(tag).toLowerCase());
  const match = (prefix: string) => tags.find((tag) => tag.startsWith(prefix));
  if (match("zh-hant") || match("zh-tw") || match("zh-hk")) return "zh-Hant";
  if (match("zh")) return "zh-Hans";
  if (match("pt")) return "pt-BR";
  if (match("ru")) return "ru";
  if (match("ja")) return "ja";
  if (match("ko")) return "ko";
  if (match("de")) return "de";
  if (match("fr")) return "fr";
  if (match("es")) return "es";
  if (match("tr")) return "tr";
  if (match("he") || match("iw")) return "he";
  return "en";
}

export class I18n {
  private catalog: LocalizationCatalog = { languages: [], strings: {} };
  private language = "en";

  load(json: string): void {
    try {
      const parsed = JSON.parse(json) as Partial<LocalizationCatalog>;
      if (parsed && Array.isArray(parsed.languages) && parsed.strings) {
        this.catalog = parsed as LocalizationCatalog;
      }
    } catch (error) {
      console.error("localization catalog is invalid", error);
    }
  }

  setLanguage(index: number): void {
    const name = this.catalog.languages[index];
    if (name) this.language = name;
    if (typeof document !== "undefined") document.documentElement.lang = this.language;
  }

  followSystem(): void {
    this.language = systemLanguage();
    if (typeof document !== "undefined") document.documentElement.lang = this.language;
  }

  get currentLanguage(): string {
    return this.language;
  }

  get names(): string[] {
    return LANGUAGE_NAMES;
  }

  t = (key: string): string => {
    const row = this.catalog.strings[key];
    return (row && (row[this.language] || row.en)) || key;
  };

  /** Present for the old script API; React views call `t` directly. */
  apply(root: ParentNode = document): void {
    root.querySelectorAll<HTMLElement>("[data-i18n]").forEach((element) => {
      element.textContent = this.t(element.dataset.i18n ?? "");
    });
    root.querySelectorAll<HTMLInputElement>("[data-i18n-placeholder]").forEach((element) => {
      element.placeholder = this.t(element.dataset.i18nPlaceholder ?? "");
    });
  }
}

export const i18n = new I18n();

export function installLegacyI18n(): void {
  if (typeof window === "undefined") return;
  // Keep the old global available for anything that still reads it.
  (window as unknown as { CaCrRemoteI18n: unknown }).CaCrRemoteI18n = i18n;
}
