import type { ButtonHTMLAttributes, ReactNode, Ref } from "react";
import s from "./Button.module.css";
import { Icon, type IconName } from "./Icon";

export type ButtonVariant = "primary" | "secondary" | "ghost" | "danger" | "danger-solid";

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  size?: "sm" | "md";
  icon?: IconName;
  loading?: boolean;
  /** Icon-only buttons need a label; it becomes the accessible name. */
  label?: string;
  children?: ReactNode;
  ref?: Ref<HTMLButtonElement>;
}

export function Button({ variant = "secondary", size = "md", icon, loading, label, children, className, disabled, type = "button", ref, ...rest }: ButtonProps) {
  const iconOnly = !children;
  return (
    <button
      ref={ref}
      type={type}
      className={[s.button, s[variant], s[size], iconOnly ? s.iconOnly : "", className].filter(Boolean).join(" ")}
      disabled={disabled || loading}
      data-loading={loading ? "" : undefined}
      aria-busy={loading || undefined}
      aria-label={iconOnly ? label : rest["aria-label"]}
      {...rest}
    >
      {icon && <Icon name={icon} size={size === "sm" ? 16 : 18} />}
      {children && <span className={s.label}>{children}</span>}
    </button>
  );
}
