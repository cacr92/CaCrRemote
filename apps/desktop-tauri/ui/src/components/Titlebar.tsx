import { useApp } from "../state/AppContext";
import { LANGUAGE_NAMES, languageValue } from "../lib/i18n";

const VIEWS = [
  { view: "connect", label: "设备" },
  { view: "gallery", label: "设备墙" },
  { view: "settings", label: "设置" },
  { view: "about", label: "关于" },
];

export function Titlebar() {
  const { t, view, selectView, languageSelection, changeLanguage, buildInfo } = useApp();
  return (
    <header className="titlebar">
      <div className="brand">
        <span className="logo">CD</span>
        <span className="product">CaCrRemote</span>
        <span id="version" className="version">
          {buildInfo ? "v" + buildInfo.version : ""}
        </span>
      </div>
      <nav className="tabs">
        {VIEWS.map((item) => (
          <button
            key={item.view}
            className={"tab" + (view === item.view ? " is-active" : "")}
            data-view={item.view}
            data-i18n={item.label}
            onClick={() => selectView(item.view)}
          >
            {t(item.label)}
          </button>
        ))}
      </nav>
      <select
        id="language"
        className="language"
        aria-label="Language"
        value={String(languageSelection)}
        onChange={(event) => void changeLanguage(Number(event.target.value))}
      >
        <option value="10">{t("跟随系统")}</option>
        {LANGUAGE_NAMES.map((name, index) => (
          <option key={name} value={String(languageValue(index))}>
            {name}
          </option>
        ))}
      </select>
    </header>
  );
}
