"use client";

import { type Place, track } from "@/lib/analytics";

/// A link off the site that counts its clicks.
export function Out({
  href,
  event,
  place,
  className,
  children,
}: {
  href: string;
  event: "download_clicked" | "github_clicked";
  place: Place;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <a className={className} href={href} onClick={() => track(event, { place })}>
      {children}
    </a>
  );
}
