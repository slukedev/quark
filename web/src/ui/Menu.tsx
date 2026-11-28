import { Menu as Base } from "@base-ui/react/menu";
import type { ReactElement, ReactNode } from "react";
import s from "./Menu.module.css";

export interface MenuItem {
  label: string;
  onSelect: () => void;
  danger?: boolean;
  disabled?: boolean;
}

export function Menu({ trigger, items, label }: { trigger: ReactElement; items: (MenuItem | "separator")[]; label: string }) {
  return (
    <Base.Root>
      <Base.Trigger render={trigger} aria-label={label} />
      <Base.Portal>
        <Base.Positioner className={s.positioner} sideOffset={4} align="end">
          <Base.Popup className={s.popup}>
            {items.map((it, i) =>
              it === "separator" ? (
                <Base.Separator key={`sep-${i}`} className={s.separator} />
              ) : (
                <Base.Item key={it.label} className={s.item} data-danger={it.danger ? "" : undefined} disabled={it.disabled} onClick={it.onSelect}>
                  {it.label}
                </Base.Item>
              ),
            )}
          </Base.Popup>
        </Base.Positioner>
      </Base.Portal>
    </Base.Root>
  );
}

export function MenuLabel({ children }: { children: ReactNode }) {
  return <span className={s.label}>{children}</span>;
}
