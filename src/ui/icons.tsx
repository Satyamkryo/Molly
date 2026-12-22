/** Small stroked outline icons (1.5-1.8px), coloured by the caller
 * through `color`. Paths follow the design screens. */

interface IconProps {
  size?: number;
}

function base(size: number, children: React.ReactNode) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {children}
    </svg>
  );
}

export function HomeIcon({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <path d="M12 3l9 8h-3v9h-5v-6h-2v6H6v-9H3z" />
    </svg>
  );
}

export function GalleryIcon({ size = 20 }: IconProps) {
  return base(
    size,
    <>
      <rect x="4" y="4" width="7" height="7" rx="1.5" />
      <rect x="13" y="4" width="7" height="7" rx="1.5" />
      <rect x="4" y="13" width="7" height="7" rx="1.5" />
      <rect x="13" y="13" width="7" height="7" rx="1.5" />
    </>,
  );
}

export function SettingsIcon({ size = 20 }: IconProps) {
  return base(
    size,
    <>
      <path d="M4 7h10M18 7h2M4 17h2M10 17h10" />
      <circle cx="16" cy="7" r="2" />
      <circle cx="8" cy="17" r="2" />
    </>,
  );
}

export function CubeIcon({ size = 20 }: IconProps) {
  return base(
    size,
    <>
      <path d="M12 3l8 4.5v9L12 21l-8-4.5v-9z" />
      <path d="M12 12l8-4.5M12 12L4 7.5M12 12v9" />
    </>,
  );
}

export function PlusIcon({ size = 24 }: IconProps) {
  return base(
    size,
    <path d="M12 5v14M5 12h14" />,
  );
}

export function ArrowUpIcon({ size = 18 }: IconProps) {
  return base(
    size,
    <path d="M12 19V5M5 12l7-7 7 7" />,
  );
}

export function ChevronUpIcon({ size = 14 }: IconProps) {
  return base(size, <path d="M6 15l6-6 6 6" />);
}

export function ChevronDownIcon({ size = 14 }: IconProps) {
  return base(size, <path d="M6 9l6 6 6-6" />);
}

export function SearchIcon({ size = 16 }: IconProps) {
  return base(
    size,
    <>
      <circle cx="11" cy="11" r="6" />
      <path d="M16 16l4 4" />
    </>,
  );
}

export function PanelIcon({ size = 18 }: IconProps) {
  return base(
    size,
    <>
      <rect x="3" y="4" width="18" height="16" rx="3" />
      <path d="M15 4v16" />
    </>,
  );
}

export function ExpandIcon({ size = 16 }: IconProps) {
  return base(size, <path d="M14 4h6v6M10 20H4v-6M20 4l-7 7M4 20l7-7" />);
}

export function CompressIcon({ size = 16 }: IconProps) {
  return base(size, <path d="M4 14h6v6M20 10h-6V4M14 10l7-7M10 14l-7 7" />);
}

export function XIcon({ size = 20 }: IconProps) {
  return base(size, <path d="M6 6l12 12M18 6L6 18" />);
}

export function PencilIcon({ size = 16 }: IconProps) {
  return base(size, <path d="M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z" />);
}

export function TrashIcon({ size = 16 }: IconProps) {
  return base(
    size,
    <>
      <path d="M4 7h16M9 7V5h6v2M18 7l-1 13H7L6 7" />
      <path d="M10 11v5M14 11v5" />
    </>,
  );
}

export function MonitorIcon({ size = 16 }: IconProps) {
  return base(
    size,
    <>
      <rect x="3" y="5" width="18" height="12" rx="2" />
      <path d="M8 21h8M12 17v4" />
    </>,
  );
}

export function StopIcon({ size = 16 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <rect x="6" y="6" width="12" height="12" rx="2" />
    </svg>
  );
}

export function MarkIcon({ size = 16 }: IconProps) {
  return base(size, <rect x="4" y="4" width="16" height="16" rx="2" strokeDasharray="3 3" />);
}
