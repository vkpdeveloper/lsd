"use client";

import { useState, useSyncExternalStore } from "react";
import { type Place, track } from "@/lib/analytics";
import { INSTALL, type Os } from "@/lib/links";

type System = { os: Os; name: string; prompt: string };

const UNIX: System = { os: "unix", name: "macOS and Linux", prompt: "$ " };
const WINDOWS: System = { os: "windows", name: "Windows", prompt: "PS> " };

const never = () => () => {};

/// Windows visitors start on the Windows command. The page is built ahead of
/// time, so it renders macOS and Linux first and switches once it loads.
function useDetected(): System {
  return useSyncExternalStore(
    never,
    () => (navigator.userAgent.includes("Windows") ? WINDOWS : UNIX),
    () => UNIX,
  );
}

export function Install({ place }: { place: Place }) {
  const detected = useDetected();
  const [picked, setPicked] = useState<System>();
  const [copied, setCopied] = useState(false);
  const { os, prompt } = picked ?? detected;
  const command = INSTALL[os];

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(command);
      setCopied(true);
      track("install_copied", { place, how: "button", os });
      setTimeout(() => setCopied(false), 1600);
    } catch {
      // No clipboard here: the command is on screen to select by hand.
    }
  };

  return (
    <div>
      <div className="install-os">
        {[UNIX, WINDOWS].map((system) => (
          <button
            key={system.os}
            type="button"
            aria-pressed={system.os === os}
            onClick={() => {
              setPicked(system);
              setCopied(false);
            }}
          >
            {system.name}
          </button>
        ))}
      </div>
      <div className="install">
        <code onCopy={() => track("install_copied", { place, how: "selection", os })}>
          <span aria-hidden>{prompt}</span>
          {command}
        </code>
        <button type="button" onClick={copy}>
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
    </div>
  );
}
