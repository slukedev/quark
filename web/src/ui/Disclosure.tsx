import { Collapsible } from "@base-ui/react/collapsible";
import type { ReactNode } from "react";
import { Icon } from "./Icon";
import s from "./bits.module.css";

export function Disclosure({ title, children, defaultOpen, id }: { title: ReactNode; children: ReactNode; defaultOpen?: boolean; id?: string }) {
  return (
    <Collapsible.Root defaultOpen={defaultOpen} className={s.disclosure}>
      <Collapsible.Trigger className={s.disclosureTrigger} id={id}>
        <Icon name="chevronRight" size={16} className={s.disclosureIcon} />
        {title}
      </Collapsible.Trigger>
      <Collapsible.Panel className={s.disclosurePanel}>{children}</Collapsible.Panel>
    </Collapsible.Root>
  );
}

