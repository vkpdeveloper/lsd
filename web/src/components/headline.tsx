"use client";

import { useRef } from "react";
import { calm } from "@/lsd/trip";

/// The headline's colored echoes lean toward the pointer. They move only
/// while it moves, and stay where it left them.
export function Headline() {
  const el = useRef<HTMLHeadingElement>(null);
  const queued = useRef(0);
  return (
    <h1
      ref={el}
      className="headline"
      onPointerMove={(e) => {
        if (e.pointerType !== "mouse" || queued.current || calm()) return;
        const { clientX, clientY } = e;
        queued.current = requestAnimationFrame(() => {
          queued.current = 0;
          const h = el.current;
          if (!h) return;
          const r = h.getBoundingClientRect();
          h.style.setProperty("--px", (((clientX - r.left) / r.width) * 2 - 1).toFixed(2));
          h.style.setProperty("--py", (((clientY - r.top) / r.height) * 2 - 1).toFixed(2));
        });
      }}
    >
      <span>Get Your </span>
      <span>
        <em>LSD</em> Today
      </span>
    </h1>
  );
}
