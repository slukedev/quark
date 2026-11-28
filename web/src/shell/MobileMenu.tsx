import { Drawer } from "@base-ui/react/drawer";
import type { ReactNode } from "react";
import { Icon } from "../ui/Icon";
import s from "./Shell.module.css";

export default function MobileMenu({ open, onOpenChange, children }: { open: boolean; onOpenChange: (o: boolean) => void; children: ReactNode }) {
  return (
          <Drawer.Root open={open} onOpenChange={onOpenChange} swipeDirection="left">
            <Drawer.Trigger className={s.menuButton} aria-label="Menu">
              <Icon name="menu" />
            </Drawer.Trigger>
            <Drawer.Portal>
              <Drawer.Backdrop className={s.drawerBackdrop} />
              <Drawer.Viewport className={s.drawerViewport}>
                <Drawer.Popup className={s.drawer} aria-label="Menu">
                  <Drawer.Title className="sr-only">Menu</Drawer.Title>
                  {children}
                </Drawer.Popup>
              </Drawer.Viewport>
            </Drawer.Portal>
          </Drawer.Root>
  );
}
