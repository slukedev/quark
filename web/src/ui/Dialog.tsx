import { Dialog as Base } from "@base-ui/react/dialog";
import { useState, type ComponentProps, type ReactNode } from "react";
import { ApiError } from "../lib/api";
import { Button } from "./Button";
import { HoldButton } from "./HoldButton";
import { Icon } from "./Icon";
import { Notice } from "./bits";
import s from "./Dialog.module.css";

type FinalFocus = ComponentProps<typeof Base.Popup>["finalFocus"];

export function Dialog({ open, onOpenChange, title, children, footer, wide, finalFocus }: { open: boolean; onOpenChange: (open: boolean) => void; title: ReactNode; children: ReactNode; footer?: ReactNode; wide?: boolean; finalFocus?: FinalFocus }) {
  return (
    <Base.Root open={open} onOpenChange={(o) => onOpenChange(o)}>
      <Base.Portal>
        <Base.Backdrop className={s.backdrop} />
        <Base.Viewport className={s.viewport}>
          <Base.Popup className={s.popup} data-wide={wide ? "" : undefined} finalFocus={finalFocus}>
            <div className={s.head}>
              <Base.Title className={s.title}>{title}</Base.Title>
              <Base.Close className={s.close} aria-label="Close">
                <Icon name="close" size={18} />
              </Base.Close>
            </div>
            <div className={s.body}>{children}</div>
            {footer && <div className={s.footer}>{footer}</div>}
          </Base.Popup>
        </Base.Viewport>
      </Base.Portal>
    </Base.Root>
  );
}

export function ConfirmDialog({ open, onOpenChange, title, consequences, confirmLabel, onConfirm, danger, hold, children, finalFocus }: { open: boolean; onOpenChange: (o: boolean) => void; title: string; consequences?: ReactNode[]; confirmLabel: string; onConfirm: () => Promise<unknown>; danger?: boolean; hold?: boolean; children?: ReactNode; finalFocus?: FinalFocus }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function run() {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await onConfirm();
      onOpenChange(false);
    } catch (e) {
      setError(e instanceof ApiError || e instanceof Error ? e.message : "That didn't work. Try again.");
    } finally {
      setBusy(false);
    }
  }
  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (!o) setError(null);
        onOpenChange(o);
      }}
      title={title}
      finalFocus={finalFocus}
      footer={
        <>
          <Base.Close render={<Button variant="ghost" />}>Cancel</Base.Close>
          {hold ? (
            <HoldButton onConfirm={run} loading={busy}>
              {confirmLabel}
            </HoldButton>
          ) : (
            <Button variant={danger ? "danger-solid" : "primary"} onClick={run} loading={busy}>
              {confirmLabel}
            </Button>
          )}
        </>
      }
    >
      {consequences && consequences.length > 0 && (
        <ul className={s.consequences}>
          {consequences.map((c, i) => (
            <li key={i}>{c}</li>
          ))}
        </ul>
      )}
      {children}
      {error && <Notice tone="fault">{error}</Notice>}
    </Dialog>
  );
}

export const DialogClose = Base.Close;
