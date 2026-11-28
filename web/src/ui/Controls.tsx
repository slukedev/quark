import { Radio } from "@base-ui/react/radio";
import { RadioGroup } from "@base-ui/react/radio-group";
import { Select as BaseSelect } from "@base-ui/react/select";
import { Switch as BaseSwitch } from "@base-ui/react/switch";
import type { ReactNode } from "react";
import { Icon } from "./Icon";
import s from "./Controls.module.css";

export function Switch({ checked, onChange, disabled, id, "aria-label": label, "aria-describedby": describedBy }: { checked: boolean; onChange: (v: boolean) => void; disabled?: boolean; id?: string; "aria-label"?: string; "aria-describedby"?: string }) {
  return (
    <BaseSwitch.Root className={s.switch} checked={checked} onCheckedChange={(v) => onChange(v)} disabled={disabled} id={id} aria-label={label} aria-describedby={describedBy}>
      <BaseSwitch.Thumb className={s.thumb} />
    </BaseSwitch.Root>
  );
}

export interface Option<V extends string> {
  value: V;
  label: ReactNode;
  disabled?: boolean;
}

export function Segmented<V extends string>({ value, onChange, options, disabled, "aria-label": label, size = "md", stretch }: { value: V; onChange: (v: V) => void; options: Option<V>[]; disabled?: boolean; "aria-label": string; size?: "sm" | "md"; stretch?: boolean }) {
  return (
    <RadioGroup className={s.segmented} data-size={size} data-stretch={stretch ? "" : undefined} value={value} onValueChange={(v) => onChange(v as V)} disabled={disabled} aria-label={label}>
      {options.map((o) => (
        <Radio.Root key={o.value} value={o.value} className={s.segment} disabled={o.disabled}>
          {o.label}
        </Radio.Root>
      ))}
    </RadioGroup>
  );
}

export function Select<V extends string>({ value, onChange, options, disabled, "aria-label": label, id }: { value: V; onChange: (v: V) => void; options: { value: V; label: string }[]; disabled?: boolean; "aria-label"?: string; id?: string }) {
  return (
    <BaseSelect.Root items={options} value={value} onValueChange={(v) => v !== null && onChange(v as V)} disabled={disabled}>
      <BaseSelect.Trigger className={s.selectTrigger} aria-label={label} id={id}>
        <BaseSelect.Value className={s.selectValue} />
        <BaseSelect.Icon className={s.selectIcon}>
          <Icon name="chevronDown" size={16} />
        </BaseSelect.Icon>
      </BaseSelect.Trigger>
      <BaseSelect.Portal>
        <BaseSelect.Positioner className={s.positioner} sideOffset={6} alignItemWithTrigger={false}>
          <BaseSelect.Popup className={s.popup}>
            <BaseSelect.List className={s.list}>
              {options.map((o) => (
                <BaseSelect.Item key={o.value} value={o.value} className={s.item}>
                  <BaseSelect.ItemIndicator className={s.itemIndicator}>
                    <Icon name="check" size={16} />
                  </BaseSelect.ItemIndicator>
                  <BaseSelect.ItemText>{o.label}</BaseSelect.ItemText>
                </BaseSelect.Item>
              ))}
            </BaseSelect.List>
          </BaseSelect.Popup>
        </BaseSelect.Positioner>
      </BaseSelect.Portal>
    </BaseSelect.Root>
  );
}

/** A switch with its label; the whole row is the touch target. */
export function ToggleRow({ label, description, checked, onChange, disabled }: { label: string; description?: ReactNode; checked: boolean; onChange: (v: boolean) => void; disabled?: boolean }) {
  return (
    <div
      className={s.toggleRow}
      data-disabled={disabled ? "" : undefined}
      onClick={(e) => {
        if (disabled || (e.target as Element).closest("[role=switch]")) return;
        onChange(!checked);
      }}
    >
      <span className={s.toggleText}>
        <span className={s.toggleLabel}>{label}</span>
        {description && <span className={s.toggleDescription}>{description}</span>}
      </span>
      <Switch checked={checked} onChange={onChange} disabled={disabled} aria-label={label} />
    </div>
  );
}
