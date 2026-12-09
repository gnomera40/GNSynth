import { iconShapes } from "./icons/lucide";

const shapes = {
  ...iconShapes,
  search: <><circle cx="11" cy="11" r="7" /><path d="m20 20-4-4" /></>,
  metronome: <>
    <path d="M3 21 8 4h8l5 17H3Zm1.2-4h15.6M12 17l6-13" />
    <path d="m14.5 8.5 3 1.5" />
  </>,
  lips: <>
    <path d="M2 12c3-1 5-6 7-6 1.3 0 2 .9 3 1.8C13 6.9 13.7 6 15 6c2 0 4 5 7 6-2 1.5-5.2 6-10 6S4 13.5 2 12Z" />
    <path d="M2 12c4 .5 6-1 10 0 4-1 6 .5 10 0" />
  </>,
  drum: <>
    <ellipse cx="12" cy="11" rx="9" ry="3" />
    <path d="M3 11v7c0 1.7 4 3 9 3s9-1.3 9-3v-7M6 14v5m6-5v7m6-7v5M7 3l5 5m6-5-4 5" />
  </>,
  "bass-clef": <>
    <path d="M3 20c6.5-2.5 11-6.8 11-12.1A4.9 4.9 0 0 0 9 3a4 4 0 0 0-4 4c0 1.6 1.1 3 2.6 3 1.2 0 2.1-.9 2.1-2" />
    <circle cx="19" cy="6" r=".8" fill="currentColor" />
    <circle cx="19" cy="10" r=".8" fill="currentColor" />
  </>,
  android: <g stroke="none" fill="currentColor">
    <path d="M6 8 4.5 5.4a.7.7 0 1 1 1.2-.7L7.4 7.4m9.2 0 1.7-2.7a.7.7 0 1 1 1.2.7L18 8" />
    <path fillRule="evenodd" d="M2 17a10 10 0 0 1 20 0H2Zm6-4a1 1 0 1 0 0-2 1 1 0 0 0 0 2Zm8 0a1 1 0 1 0 0-2 1 1 0 0 0 0 2Z" />
  </g>,
  windows: <path stroke="none" fill="currentColor" d="M3 3h8v8H3zm10 0h8v8h-8zM3 13h8v8H3zm10 0h8v8h-8z" />,
};

export default function Icon({ name, className }: { name: keyof typeof shapes; className?: string }) {
  return <svg
    className={className ? `app-icon ${className}` : "app-icon"}
    width="24"
    height="24"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="2"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
    focusable="false"
  >
    {shapes[name]}
  </svg>;
}
