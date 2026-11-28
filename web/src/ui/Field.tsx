import { useId, useState, type InputHTMLAttributes, type ReactNode, type Ref, type TextareaHTMLAttributes } from "react";
import s from "./Field.module.css";
import { Icon } from "./Icon";

export function Field({ label, error, description, optional, children, id, wide }: { label: string; error?: string | null; description?: ReactNode; optional?: boolean; children: (props: { id: string; "aria-describedby"?: string; "aria-invalid"?: boolean }) => ReactNode; id?: string; wide?: boolean }) {
  const auto = useId();
  const fid = id ?? auto;
  const descId = description ? `${fid}-d` : undefined;
  const errId = error ? `${fid}-e` : undefined;
  const describedBy = [errId, descId].filter(Boolean).join(" ") || undefined;
  return (
    <div className={s.field} data-wide={wide ? "" : undefined}>
      <label className={s.label} htmlFor={fid}>
        {label}
        {optional && <span className={s.optional}> (optional)</span>}
      </label>
      {children({ id: fid, ...(describedBy ? { "aria-describedby": describedBy } : {}), ...(error ? { "aria-invalid": true } : {}) })}
      {error ? (
        <p className={s.error} id={errId} role="alert">
          <span className={s.diamond} aria-hidden="true" />
          {error}
        </p>
      ) : description ? (
        <p className={s.description} id={descId}>
          {description}
        </p>
      ) : null}
    </div>
  );
}

export function Input({ mono, className, ref, after, ...rest }: InputHTMLAttributes<HTMLInputElement> & { mono?: boolean; after?: ReactNode; ref?: Ref<HTMLInputElement> }) {
  const input = <input ref={ref} className={[s.input, mono ? s.mono : "", after ? s.joined : "", className].filter(Boolean).join(" ")} {...rest} />;
  if (!after) return input;
  return (
    <div className={s.affix}>
      {input}
      <span className={s.after}>{after}</span>
    </div>
  );
}

export function TextArea({ mono, className, ref, ...rest }: TextareaHTMLAttributes<HTMLTextAreaElement> & { mono?: boolean; ref?: Ref<HTMLTextAreaElement> }) {
  return <textarea ref={ref} className={[s.input, s.textarea, mono ? s.mono : "", className].filter(Boolean).join(" ")} {...rest} />;
}

export function PasswordInput(props: InputHTMLAttributes<HTMLInputElement> & { ref?: Ref<HTMLInputElement> }) {
  const [shown, setShown] = useState(false);
  return (
    <div className={s.password}>
      <Input {...props} type={shown ? "text" : "password"} spellCheck={false} autoCapitalize="off" />
      <button type="button" className={s.reveal} onClick={() => setShown((v) => !v)} aria-pressed={shown} aria-label={shown ? "Hide password" : "Show password"}>
        {shown ? "Hide" : "Show"}
      </button>
    </div>
  );
}

export function SearchInput({ value, onChange, label, ref, ...rest }: { value: string; onChange: (v: string) => void; label: string; ref?: Ref<HTMLInputElement> } & Omit<InputHTMLAttributes<HTMLInputElement>, "value" | "onChange">) {
  return (
    <div className={s.search}>
      <Icon name="search" size={18} />
      <input ref={ref} type="search" className={s.input} value={value} onChange={(e) => onChange(e.target.value)} aria-label={label} placeholder={label} spellCheck={false} autoCapitalize="off" autoComplete="off" {...rest} />
      {value && (
        <button type="button" className={s.clear} onClick={() => onChange("")} aria-label="Clear search">
          <Icon name="close" size={16} />
        </button>
      )}
    </div>
  );
}
