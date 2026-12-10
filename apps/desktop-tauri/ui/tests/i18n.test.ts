import { describe, expect, it } from "vitest";
import {
  I18n,
  languageIndexFromSetting,
  languageValue,
  systemLanguage,
} from "../src/lib/i18n";

describe("language setting mapping", () => {
  it("keeps 10 reserved for follow-system", () => {
    expect(languageValue(0)).toBe(0);
    expect(languageValue(9)).toBe(9);
    expect(languageValue(10)).toBe(11);
    expect(languageValue(11)).toBe(12);
  });

  it("maps stored settings back to catalog indexes", () => {
    expect(languageIndexFromSetting(0)).toBe(0);
    expect(languageIndexFromSetting(9)).toBe(9);
    expect(languageIndexFromSetting(10)).toBe(-1);
    expect(languageIndexFromSetting(11)).toBe(10);
    expect(languageIndexFromSetting(12)).toBe(11);
  });
});

describe("system language detection", () => {
  it("prefers traditional Chinese tags over generic zh", () => {
    expect(systemLanguage(["zh-TW"])).toBe("zh-Hant");
    expect(systemLanguage(["zh-HK"])).toBe("zh-Hant");
    expect(systemLanguage(["zh-CN"])).toBe("zh-Hans");
  });

  it("maps the remaining catalog prefixes", () => {
    expect(systemLanguage(["pt-BR"])).toBe("pt-BR");
    expect(systemLanguage(["pt-PT"])).toBe("pt-BR");
    expect(systemLanguage(["ru-RU"])).toBe("ru");
    expect(systemLanguage(["iw-IL"])).toBe("he");
    expect(systemLanguage(["en-US"])).toBe("en");
    expect(systemLanguage([])).toBe("en");
  });
});

describe("catalog lookup", () => {
  it("falls back through the selected language, English, then the key", () => {
    const i18n = new I18n();
    i18n.load(
      JSON.stringify({
        languages: ["zh-Hans", "en"],
        strings: {
          连接: { "zh-Hans": "连接", en: "Connect" },
          仅英文: { en: "English only" },
        },
      }),
    );
    i18n.setLanguage(1);
    expect(i18n.t("连接")).toBe("Connect");
    expect(i18n.t("仅英文")).toBe("English only");
    expect(i18n.t("缺失")).toBe("缺失");
    i18n.setLanguage(0);
    expect(i18n.t("连接")).toBe("连接");
    expect(i18n.t("仅英文")).toBe("English only");
  });
});
