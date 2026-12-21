// Unified D3 Silicon Suite brand mark for InFormal:
// Pure-white macOS squircle + subtle graphite inner die keyline + centered bold
// `#1D1D1F` "in" + Silicon Emerald `#248A3D` formal entailment turnstile "⊢".

import { useId } from "react";

/** InFormal geometric vector mark. */
export function Logo({ size = 18, className = "" }: { size?: number; className?: string }) {
  const uid = useId().replace(/:/g, "");
  const clipId = `informal-d3-clip-${uid}`;
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      className={`brand-logo ${className}`.trim()}
      aria-hidden="true"
    >
      <defs>
        <clipPath id={clipId}>
          <rect x="3" y="3" width="58" height="58" rx="14" ry="14" />
        </clipPath>
      </defs>
      <g clipPath={`url(#${clipId})`}>
        <rect x="3" y="3" width="58" height="58" fill="#FFFFFF" />
        <rect
          x="7"
          y="7"
          width="50"
          height="50"
          rx="10.5"
          ry="10.5"
          fill="none"
          stroke="#1D1D1F"
          strokeOpacity="0.12"
          strokeWidth="0.75"
        />
        <text
          x="32"
          y="32.5"
          textAnchor="middle"
          dominantBaseline="central"
          fontFamily="SF Pro Display, -apple-system, Helvetica Neue, Arial, sans-serif"
          fontSize="17.25"
          fontWeight="800"
          letterSpacing="-0.45"
        >
          <tspan fill="#1D1D1F">in</tspan>
          <tspan fill="#248A3D">⊢</tspan>
        </text>
      </g>
      <rect
        x="3.5"
        y="3.5"
        width="57"
        height="57"
        rx="13.5"
        ry="13.5"
        stroke="#D1D1D6"
        strokeWidth="1.2"
      />
    </svg>
  );
}
