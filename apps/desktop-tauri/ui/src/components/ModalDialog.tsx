import { useEffect, useRef } from "react";
import type { ReactNode } from "react";

interface ModalDialogProps {
  id: string;
  open: boolean;
  onClose: () => void;
  className?: string;
  children: ReactNode;
}

/** Keeps the imperative `<dialog>` API in step with React state. */
export function ModalDialog({
  id,
  open,
  onClose,
  className = "file-browser panel",
  children,
}: ModalDialogProps) {
  const ref = useRef<HTMLDialogElement | null>(null);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (open) {
      if (!dialog.open) dialog.showModal();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open]);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    const handleClose = () => onClose();
    dialog.addEventListener("close", handleClose);
    return () => dialog.removeEventListener("close", handleClose);
  }, [onClose]);

  return (
    <dialog id={id} ref={ref} className={className}>
      {children}
    </dialog>
  );
}
