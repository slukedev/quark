import type { SVGProps } from "react";

/** One authored icon set on a 20px grid, 1.6 stroke, round joins. */
const PATHS = {
  overview: "M3.5 10.5 10 4l6.5 6.5M5.5 8.8V16h3.3v-4h2.4v4h3.3V8.8",
  people: "M7.5 9.2a2.7 2.7 0 1 0 0-5.4 2.7 2.7 0 0 0 0 5.4ZM2.8 16.2c.4-2.8 2.3-4.4 4.7-4.4s4.3 1.6 4.7 4.4M13.2 4a2.6 2.6 0 0 1 0 5.1M14.6 11.9c1.6.4 2.7 1.8 3 4.3",
  groups: "M3.5 5.8c0-1 .8-1.8 1.8-1.8h9.4c1 0 1.8.8 1.8 1.8v6c0 1-.8 1.8-1.8 1.8H9.2L5.8 16.4v-2.8h-.5c-1 0-1.8-.8-1.8-1.8v-6Z",
  settings: "M4 6h7M15 6h1M4 14h1M9 14h7M13 4v4M7 12v4",
  account: "M10 9.5a3 3 0 1 0 0-6 3 3 0 0 0 0 6ZM4.3 16.5c.6-3 2.8-4.8 5.7-4.8s5.1 1.8 5.7 4.8",
  plus: "M10 4.5v11M4.5 10h11",
  search: "M8.8 14.2a5.4 5.4 0 1 0 0-10.8 5.4 5.4 0 0 0 0 10.8ZM12.8 12.8l3.7 3.7",
  more: "M5 10h.01M10 10h.01M15 10h.01",
  copy: "M7.5 7.5V5.3c0-1 .8-1.8 1.8-1.8h5.4c1 0 1.8.8 1.8 1.8v5.4c0 1-.8 1.8-1.8 1.8h-2.2M5.3 7.5h5.4c1 0 1.8.8 1.8 1.8v5.4c0 1-.8 1.8-1.8 1.8H5.3c-1 0-1.8-.8-1.8-1.8V9.3c0-1 .8-1.8 1.8-1.8Z",
  check: "m4.8 10.4 3.4 3.3 7-7.4",
  close: "m5.5 5.5 9 9M14.5 5.5l-9 9",
  qr: "M3.5 3.5h5v5h-5zM11.5 3.5h5v5h-5zM3.5 11.5h5v5h-5zM11.5 11.5h2v2h-2zM14.5 14.5h2v2h-2zM14.5 11.5h2M11.5 16.5h2",
  external: "M8.5 4.5h-3c-.6 0-1 .4-1 1v9c0 .6.4 1 1 1h9c.6 0 1-.4 1-1v-3M11.5 4.5h4v4M15.2 4.8 9.5 10.5",
  signout: "M8 4.5H5.5c-.6 0-1 .4-1 1v9c0 .6.4 1 1 1H8M12 6.5 15.5 10 12 13.5M15.5 10H8",
  menu: "M3.5 6h13M3.5 10h13M3.5 14h13",
  chevronDown: "m6 8 4 4 4-4",
  chevronRight: "m8 6 4 4-4 4",
  arrowUp: "M10 15.5v-11M5.5 9 10 4.5 14.5 9",
  link: "M8.6 11.4a3 3 0 0 0 4.2 0l2.4-2.4a3 3 0 0 0-4.2-4.2l-1 1M11.4 8.6a3 3 0 0 0-4.2 0L4.8 11a3 3 0 0 0 4.2 4.2l1-1",
  key: "M12.5 9.5a3.5 3.5 0 1 0-3-3.4L3.5 12v3h3v-1.5H8V12h1.5l1.7-1.7c.4.1.8.2 1.3.2ZM13.5 6.3h.01",
  phone: "M7 3.5h6c.6 0 1 .4 1 1v11c0 .6-.4 1-1 1H7c-.6 0-1-.4-1-1v-11c0-.6.4-1 1-1ZM9.2 14h1.6",
  globe: "M10 16.5a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13ZM3.5 10h13M10 3.5c1.7 1.8 2.5 4 2.5 6.5s-.8 4.7-2.5 6.5c-1.7-1.8-2.5-4-2.5-6.5s.8-4.7 2.5-6.5Z",
  refresh: "M15.5 9.5a5.5 5.5 0 1 1-1.8-4.1M15.5 3.8v3.5H12",
  trash: "M4.5 6h11M8 6V4.5h4V6M6 6l.7 9.2c0 .7.6 1.3 1.3 1.3h4c.7 0 1.3-.6 1.3-1.3L14 6",
  shield: "M10 3.5 15.5 5.5v4.2c0 3.2-2.3 5.9-5.5 6.8-3.2-.9-5.5-3.6-5.5-6.8V5.5L10 3.5Z",
} as const;

export type IconName = keyof typeof PATHS;

export function Icon({ name, size = 20, ...rest }: { name: IconName; size?: number } & SVGProps<SVGSVGElement>) {
  return (
    <svg width={size} height={size} viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth={1.6} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" focusable="false" {...rest}>
      <path d={PATHS[name]} />
    </svg>
  );
}
