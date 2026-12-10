import { useApp } from "../state/AppContext";

export function Toast() {
  const { toast } = useApp();
  return (
    <div
      id="toast"
      className={"toast" + (toast.visible ? " is-visible" : "") + (toast.error ? " is-error" : "")}
      role="status"
      aria-live="polite"
    >
      {toast.message}
    </div>
  );
}
