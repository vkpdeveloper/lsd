/// lsd's mark (assets/lsd-logo-dark.svg): the bowl of the d is a sun over two hills.
export function Logo({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 382 268" className={className} role="img" aria-label="lsd">
      <defs>
        <linearGradient id="logo-sky" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor="#FFC857" />
          <stop offset="1" stopColor="#FF6F59" />
        </linearGradient>
        <clipPath id="logo-bowl">
          <circle cx="278" cy="184" r="84" />
        </clipPath>
      </defs>
      <g clipPath="url(#logo-bowl)">
        <rect x="194" y="100" width="168" height="168" fill="url(#logo-sky)" />
        <circle cx="288.1" cy="157.1" r="21.8" fill="#FFF3C4" />
        <polygon points="185.6,276.4 254.5,187.4 294.8,224.3 328.4,200.8 370.4,237.8 370.4,276.4" fill="#5B7CFA" />
        <polygon points="185.6,276.4 241,217.6 304.9,276.4" fill="#3B4FD8" />
      </g>
      <g fill="none" stroke="#F4F3EF" strokeWidth="40" strokeLinecap="round">
        <line x1="20" y1="20" x2="20" y2="248" />
        <path d="M160 138 C 152 126, 138 120, 120 120 C 98 120, 84 132, 84 151 C 84 193, 162 173, 162 214 C 162 235, 144 248, 120 248 C 100 248, 84 240, 76 228" />
        <line x1="362" y1="20" x2="362" y2="248" />
      </g>
    </svg>
  );
}

/// Rings behind the headline. Their colors follow the page's hue.
export function Rings() {
  const rings = Array.from({ length: 13 }, (_, i) => i);
  return (
    <svg viewBox="0 0 600 600" className="rings" aria-hidden>
      {rings.map((i) => (
        <circle
          key={i}
          cx="300"
          cy="300"
          r={22 + i * 22}
          fill="none"
          strokeWidth={i % 2 ? 9 : 14}
          style={{ stroke: `hsl(calc(var(--hue) + ${60 + i * 31}) var(--sat) 60%)` }}
        />
      ))}
    </svg>
  );
}
