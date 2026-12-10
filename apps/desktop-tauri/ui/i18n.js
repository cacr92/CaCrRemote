// Localization over the repository catalog (localization/catalog.json).
(function () {
  "use strict";

  const names = [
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

  const systemLanguage = () => {
    const preferred = (navigator.languages || [navigator.language || "en"]).map((tag) =>
      String(tag).toLowerCase()
    );
    const match = (prefix) => preferred.find((tag) => tag.startsWith(prefix));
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
  };

  let catalog = { languages: [], strings: {} };
  let language = "en";

  function load(json) {
    try {
      const parsed = JSON.parse(json);
      if (parsed && Array.isArray(parsed.languages) && parsed.strings) catalog = parsed;
    } catch (error) {
      console.error("localization catalog is invalid", error);
    }
  }

  function setLanguage(index) {
    const name = catalog.languages[index];
    if (name) language = name;
    document.documentElement.lang = language;
    apply();
  }

  function followSystem() {
    language = systemLanguage();
    document.documentElement.lang = language;
    apply();
  }

  function t(key) {
    const row = catalog.strings[key];
    return (row && (row[language] || row.en)) || key;
  }

  function apply(root = document) {
    root.querySelectorAll("[data-i18n]").forEach((element) => {
      element.textContent = t(element.dataset.i18n);
    });
    root.querySelectorAll("[data-i18n-placeholder]").forEach((element) => {
      element.placeholder = t(element.dataset.i18nPlaceholder);
    });
  }

  window.CaCrRemoteI18n = { load, setLanguage, followSystem, t, apply, names };
})();