import { useApp } from "../state/AppContext";

interface SelfHostViewProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
}

/** The self-hosted toggle in the connection panel. */
export function SelfHostView({ checked, onChange }: SelfHostViewProps) {
  const { t } = useApp();
  return (
    <label className="row">
      <span data-i18n="自托管">{t("自托管")}</span>
      <input
        type="checkbox"
        id="self-hosted"
        checked={checked}
        onChange={(event) => onChange(event.target.checked)}
      />
    </label>
  );
}
