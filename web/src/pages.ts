import { lazy, type ComponentType } from "react";

function page<T extends ComponentType>(load: () => Promise<{ default: T }>) {
  const C = lazy(load);
  return { C, load };
}

export const pages = {
  overview: page(() => import("./routes/Overview")),
  people: page(() => import("./routes/People")),
  groups: page(() => import("./routes/Groups")),
  settings: page(() => import("./routes/Settings")),
  update: page(() => import("./routes/Update")),
  account: page(() => import("./routes/Account")),
  signIn: page(() => import("./routes/SignIn")),
};

export type PageId = keyof typeof pages;
