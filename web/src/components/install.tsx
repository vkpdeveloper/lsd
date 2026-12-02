"use client";

import { useState } from "react";
import { type Place, track } from "@/lib/analytics";

export const INSTALL = "curl -fsSL https://raw.githubusercontent.com/vkpdeveloper/lsd/main/install.sh | sh";
export const RELEASES = "https://github.com/vkpdeveloper/lsd/releases/latest";

export function Install({ place }: { place: Place }) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(INSTALL);
      setCopied(true);
      track("install_copied", { place, how: "button" });
      setTimeout(() => setCopied(false), 1600);
    } catch {
      // No clipboard here: the command is on screen to select by hand.
    }
  };
  return (
    <div className="install">
      <code onCopy={() => track("install_copied", { place, how: "selection" })}>
        <span aria-hidden>$ </span>
        {INSTALL}
      </code>
      <button type="button" onClick={copy}>
        {copied ? "Copied" : "Copy"}
      </button>
    </div>
  );
}
