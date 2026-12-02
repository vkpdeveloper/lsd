"use client";

import { press } from "./terminal";

// lsd's own keys, for a screen with no keyboard. Each button sends the real
// key and says what it does, so the pad teaches the keys as it goes.
const KEYS: [cap: string, label: string, keys: string[]][] = [
  ["Esc", "Cancel", ["escape"]],
  ["k", "Up", ["k"]],
  ["-", "Out", ["-"]],
  ["Space", "Look", ["space"]],
  ["?", "Keys", ["?"]],
  ["/", "Filter", ["/"]],
  [":", "Command", [":"]],
  ["h", "Left", ["h"]],
  ["j", "Down", ["j"]],
  ["l", "Right", ["l"]],
  ["Enter", "Open", ["enter"]],
  ["t", "Tab", ["t"]],
  ["m", "Mark", ["m"]],
  ["u", "Undo", ["u"]],
  ["yy", "Copy", ["y", "y"]],
  ["p", "Paste", ["p"]],
  ["r", "Rename", ["r"]],
  ["D", "Trash", ["D"]],
  ["a", "Folder", ["a"]],
  [".", "Hidden", ["."]],
  ["q", "Quit", ["q"]],
];

export function Keypad() {
  return (
    <div className="keypad" role="group" aria-label="lsd keys">
      {KEYS.map(([cap, label, keys]) => (
        <button key={cap} type="button" onClick={() => press(keys)}>
          <b>{cap}</b>
          <span>{label}</span>
        </button>
      ))}
    </div>
  );
}
