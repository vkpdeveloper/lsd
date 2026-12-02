"use client";

import { useSyncExternalStore } from "react";
import { VIEWS } from "@/lsd/app";
import { HOME } from "@/lsd/fs";
import { lsd } from "@/lsd/lsd";
import { getNone, getSeen, subscribe } from "@/lsd/trip";
import { track } from "@/lib/analytics";
import { reveal } from "./terminal";

interface Try {
  label: string;
  /// What lsd reports once it has been done, by this button or by hand.
  done: string[];
  run: () => void;
}

/// Goes to a file, then presses keys on it.
const on = (path: string, keys: string[]) => () => {
  lsd.app.jump(`${HOME}/${path}`);
  lsd.keys(keys);
};

const keys = (list: string[]) => () => {
  lsd.app.reset();
  lsd.keys(list);
};

const TRIES: Try[] = [
  {
    label: "Change the view",
    done: VIEWS.map((v) => `view:${v}`),
    run: () => {
      const next = VIEWS[(VIEWS.indexOf(lsd.app.t.view) + 1) % VIEWS.length];
      lsd.app.reset();
      lsd.keys(["z", next[0]]);
    },
  },
  { label: "Quick Look a picture", done: ["quicklook"], run: on("Pictures/Sunrise.jpg", ["space"]) },
  { label: "Filter a folder", done: ["filter"], run: on("Pictures/Dahlia.png", ["/", "p", "o", "enter"]) },
  { label: "Search the keys", done: ["help-search"], run: keys(["?", "/", "c", "o", "p", "y"]) },
  { label: "Open a table", done: ["table"], run: on("Documents/Budget.csv", ["enter"]) },
  { label: "Explore a database", done: ["db"], run: on("Documents/garden.db", ["enter"]) },
  { label: "Look inside a zip", done: ["archive"], run: on("Downloads/website.zip", ["enter"]) },
  { label: "See what git changed", done: ["diff"], run: on("Developer/sunroom/src/main.rs", ["g", "D"]) },
  { label: "Trash a file", done: ["trash"], run: on("Desktop/todo.txt", ["D", "y"]) },
  { label: "Undo that", done: ["undo"], run: keys(["u"]) },
  { label: "Put it back", done: ["putback"], run: on(".Trash/Launch draft.txt", ["b"]) },
  {
    label: "Read a .env",
    done: ["env"],
    run: () => {
      lsd.app.jump(`${HOME}/Developer/sunroom/.env`);
      lsd.keys(lsd.app.reveal ? ["space"] : ["z", "v", "space"]);
    },
  },
  { label: "Visit a server", done: ["server"], run: keys([":", "c", "d", "space", "w", "e", "b", ":", "enter"]) },
  { label: "Open a tab", done: ["tab"], run: keys(["t"]) },
  { label: "See what fills the disk", done: ["storage"], run: keys(["g", "f"]) },
  { label: "Come down", done: ["quit"], run: keys(["Z", "Z"]) },
];

export function Tries() {
  const seen = useSyncExternalStore(subscribe, getSeen, getNone);
  return (
    <ul className="tries">
      {TRIES.map((t) => {
        const done = t.done.some((d) => seen.includes(d));
        return (
          <li key={t.label}>
            <button
              type="button"
              data-done={done || undefined}
              onClick={() => {
                // After quitting, anything else starts lsd again first.
                if (lsd.getFrame()?.quit) lsd.key("enter");
                t.run();
                reveal();
                track("demo_try_clicked", { label: t.label });
              }}
            >
              <i aria-hidden>{done ? "●" : "○"}</i>
              {t.label}
            </button>
          </li>
        );
      })}
    </ul>
  );
}
