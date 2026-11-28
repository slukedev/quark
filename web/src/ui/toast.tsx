import { Toast } from "@base-ui/react/toast";
import type { ReactNode } from "react";
import { StateLine } from "./bits";
import { Icon } from "./Icon";
import s from "./toast.module.css";

const manager = Toast.createToastManager();

type Tone = "ok" | "attention" | "fault";

function add(tone: Tone, title: string, description?: string, timeout?: number) {
  manager.add({ title, description, type: tone, timeout: timeout ?? (tone === "fault" ? 8000 : description ? 6000 : 3500), priority: tone === "fault" ? "high" : "low" });
}

export const toast = {
  success: (title: string, description?: string) => add("ok", title, description),
  attention: (title: string, description?: string) => add("attention", title, description),
  error: (title: string, description?: string) => add("fault", title, description),
};

function List() {
  const { toasts } = Toast.useToastManager();
  return toasts.map((t) => (
    <Toast.Root key={t.id} toast={t} className={s.toast} swipeDirection={["down", "right"]}>
      <Toast.Content className={s.content}>
        <StateLine state={(t.type as Tone) === "fault" ? "fault" : (t.type as Tone) === "attention" ? "attention" : "ok"} />
        <div className={s.text}>
          <Toast.Title className={s.title} />
          <Toast.Description className={s.description} />
        </div>
        <Toast.Close className={s.close} aria-label="Dismiss">
          <Icon name="close" size={16} />
        </Toast.Close>
      </Toast.Content>
    </Toast.Root>
  ));
}

export function Toaster({ children }: { children: ReactNode }) {
  return (
    <Toast.Provider toastManager={manager} limit={3}>
      {children}
      <Toast.Portal>
        <Toast.Viewport className={s.viewport} aria-label="Alerts">
          <List />
        </Toast.Viewport>
      </Toast.Portal>
    </Toast.Provider>
  );
}
