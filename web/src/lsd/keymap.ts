// The browser's keys. This is lsd's own table (src/tui/keymap.rs): the same
// actions, labels, groups and default keys, in the same order.

export type Group = "Move" | "Go" | "Find" | "Files" | "View" | "Tabs";
export const GROUPS: Group[] = ["Move", "Go", "Find", "Files", "View", "Tabs"];

const TABLE = [
  ["down", "Down", "Move", ["j", "ctrl+n", "down"]],
  ["up", "Up", "Move", ["k", "up"]],
  ["left", "Left, or out of the folder", "Move", ["h", "left"]],
  ["right", "Right, or into the folder", "Move", ["l", "right"]],
  ["first", "First item", "Move", ["g>g", "home"]],
  ["last", "Last item", "Move", ["G", "end"]],
  ["row_start", "Start of the row", "Move", ["0", "^"]],
  ["row_end", "End of the row", "Move", ["$"]],
  ["half_page_down", "Half page down", "Move", ["ctrl+d"]],
  ["half_page_up", "Half page up", "Move", ["ctrl+u"]],
  ["page_down", "Page down", "Move", ["page_down"]],
  ["page_up", "Page up", "Move", ["ctrl+b", "page_up"]],
  ["screen_top", "Top of the screen", "Move", ["H"]],
  ["screen_middle", "Middle of the screen", "Move", ["M"]],
  ["screen_bottom", "Bottom of the screen", "Move", ["L"]],
  ["jump_to_letter", "Next name starting with a letter", "Move", ["f"]],
  ["next_letter", "Same letter, next", "Move", [";"]],
  ["previous_letter", "Same letter, previous", "Move", [","]],
  ["scroll_down", "Scroll down", "Move", ["ctrl+e"]],
  ["scroll_up", "Scroll up", "Move", ["ctrl+y"]],
  ["open", "Open", "Go", ["enter"]],
  ["open_default", "Open in default app", "Go", ["g>x"]],
  ["parent", "Enclosing folder", "Go", ["-", "backspace"]],
  ["back", "Back", "Go", ["ctrl+o", "["]],
  ["forward", "Forward", "Go", ["tab", "]"]],
  ["home", "Home", "Go", ["~"]],
  ["pick_place", "Pick a place in the sidebar", "Go", ["g>s"]],
  ["storage", "Storage", "Go", ["g>f"]],
  ["zoxide", "Jump with zoxide", "Go", ["g>z"]],
  ["command_line", "Command line", "Go", [":"]],
  ["settings", "Settings", "Go", ["g>,"]],
  ["filter", "Filter", "Find", ["/"]],
  ["next_match", "Next match", "Find", ["n"]],
  ["previous_match", "Previous match", "Find", ["N"]],
  ["find_files", "Find files in the project", "Find", ["ctrl+f"]],
  ["search_text", "Search inside files", "Find", ["ctrl+g"]],
  ["find_home", "Find files in home", "Find", ["F", "ctrl+shift+f"]],
  ["clear", "Clear filter, then marks", "Find", ["escape"]],
  ["quick_look", "Quick Look", "Files", ["space"]],
  ["copy", "Copy", "Files", ["y"]],
  ["cut", "Cut", "Files", ["d"]],
  ["copy_selection", "Copy the selection", "Files", ["Y"]],
  ["cut_selection", "Cut the selection", "Files", ["x"]],
  ["paste", "Paste", "Files", ["p", "P"]],
  ["copy_path", "Copy path", "Files", ["y>p"]],
  ["copy_name", "Copy name", "Files", ["y>n"]],
  ["select_range", "Select a range", "Files", ["v", "V"]],
  ["other_end", "Other end of the range", "Files", ["o"]],
  ["mark", "Mark", "Files", ["m"]],
  ["rename", "Rename", "Files", ["r"]],
  ["rename_at_start", "Rename from the start", "Files", ["I"]],
  ["rename_at_end", "Rename from the end", "Files", ["A"]],
  ["replace_name", "Replace the name", "Files", ["c>w"]],
  ["replace_all", "Replace name and extension", "Files", ["c>c", "C"]],
  ["rename_many", "Rename many in your editor", "Files", ["R"]],
  ["new_folder", "New folder", "Files", ["a"]],
  ["extract", "Extract an archive", "Files", ["X"]],
  ["compress", "Compress", "Files", ["B"]],
  ["copy_to", "Copy to…", "Files", ["T"]],
  ["actions", "Run an action", "Files", ["!"]],
  ["trash", "Move to Trash", "Files", ["D", "delete"]],
  ["empty_trash", "Empty the Trash", "Files", ["E"]],
  ["put_back", "Put back from the Trash", "Files", ["b"]],
  ["undo", "Undo", "Files", ["u"]],
  ["redo", "Redo", "Files", ["ctrl+r"]],
  ["tasks", "Copies and moves in progress", "Files", ["w"]],
  ["reveal", "Show in Finder", "Files", ["O"]],
  ["tags", "Tags", "Files", ["#"]],
  ["view_icons", "Icons", "View", ["z>i"]],
  ["view_list", "List", "View", ["z>l"]],
  ["view_columns", "Columns", "View", ["z>c"]],
  ["view_gallery", "Gallery", "View", ["z>g"]],
  ["align_top", "Selection at the top", "View", ["z>t"]],
  ["align_middle", "Selection in the middle", "View", ["z>z"]],
  ["align_bottom", "Selection at the bottom", "View", ["z>b"]],
  ["toggle_hidden", "Hidden files", "View", ["z>h", "."]],
  ["toggle_env_values", ".env values", "View", ["z>v"]],
  ["toggle_preview", "Preview pane", "View", ["z>p"]],
  ["toggle_sidebar", "Sidebar", "View", ["z>s"]],
  ["toggle_mouse", "Mouse", "View", ["z>m"]],
  ["sort", "Sort by", "View", ["s"]],
  ["reverse_sort", "Reverse the order", "View", ["S"]],
  ["toggle_groups", "Groups", "View", ["z>u"]],
  ["diff", "Diff", "View", ["g>d"]],
  ["full_diff", "Full-screen diff", "View", ["g>D"]],
  ["help", "All keys", "View", ["?"]],
  ["new_tab", "New tab", "Tabs", ["t"]],
  ["next_tab", "Next tab", "Tabs", ["g>t"]],
  ["previous_tab", "Previous tab", "Tabs", ["g>T"]],
  ["close_tab", "Close tab, quit on the last", "Tabs", ["q"]],
  ["quit", "Quit", "Tabs", ["Z>Z", "Z>Q"]],
  ["quit_stay_put", "Quit, shell stays put", "Tabs", ["Q"]],
] as const satisfies readonly (readonly [string, string, Group, readonly string[]])[];

export type Action = (typeof TABLE)[number][0];

export interface Info {
  action: Action;
  label: string;
  group: Group;
  /// Each trigger as its keys in order: `g>g` is ["g", "g"].
  keys: string[][];
}

export const ACTIONS: Info[] = TABLE.map(([action, label, group, keys]) => ({
  action,
  label,
  group,
  keys: keys.map((k) => k.split(">")),
}));

const BY_ACTION = new Map(ACTIONS.map((i) => [i.action, i]));
export const info = (action: Action): Info => BY_ACTION.get(action)!;

const BOUND = new Map<string, Action>();
const PREFIXES = new Set<string>();
for (const i of ACTIONS) {
  for (const keys of i.keys) {
    BOUND.set(keys.join(">"), i.action);
    for (let n = 1; n < keys.length; n++) PREFIXES.add(keys.slice(0, n).join(">"));
  }
}

export type Lookup = { kind: "action"; action: Action } | { kind: "prefix" } | { kind: "none" };

export function lookup(keys: string[]): Lookup {
  const id = keys.join(">");
  const action = BOUND.get(id);
  if (action) return { kind: "action", action };
  return PREFIXES.has(id) ? { kind: "prefix" } : { kind: "none" };
}

/// Keys that can follow `keys`, with what each does (nothing yet, for a
/// key that only leads to more).
export function next(keys: string[]): [string, Action | undefined][] {
  const out: [string, Action | undefined][] = [];
  for (const i of ACTIONS) {
    for (const trigger of i.keys) {
      if (trigger.length <= keys.length || !keys.every((k, n) => trigger[n] === k)) continue;
      const key = trigger[keys.length];
      if (out.some(([k]) => k === key)) continue;
      out.push([key, trigger.length === keys.length + 1 ? i.action : undefined]);
    }
  }
  return out;
}

const NAMES: Record<string, string> = {
  enter: "Enter",
  escape: "Esc",
  tab: "Tab",
  backspace: "Backspace",
  delete: "Delete",
  space: "Space",
  up: "↑",
  down: "↓",
  left: "←",
  right: "→",
  home: "Home",
  end: "End",
  page_up: "PgUp",
  page_down: "PgDn",
};

/// How one key is shown: `j`, `Ctrl-d`, `Ctrl-Shift-f`, `Enter`.
export function keyLabel(key: string): string {
  const parts = key.split("+");
  const name = parts.pop() ?? "";
  const mods = parts.map((m) => `${m[0].toUpperCase()}${m.slice(1)}-`).join("");
  return mods + (NAMES[name] ?? name);
}

export const label = (keys: string[]): string => keys.map(keyLabel).join("");

export const MOVES = new Set<Action>([
  "down",
  "up",
  "left",
  "right",
  "first",
  "last",
  "row_start",
  "row_end",
  "half_page_down",
  "half_page_up",
  "page_down",
  "page_up",
  "screen_top",
  "screen_middle",
  "screen_bottom",
  "jump_to_letter",
  "next_letter",
  "previous_letter",
]);

/// Keys as hints and the `?` list show them: an operator doubled, since it
/// acts on the selection that way (`yy`), and the jump with its letter (`fx`).
export function shown(action: Action, keys: string[]): string {
  const all = action === "copy" || action === "cut" ? [...keys, ...keys] : [...keys];
  if (action === "jump_to_letter") all.push("x");
  return label(all);
}

export const keyOf = (action: Action): string => shown(action, info(action).keys[0]);

/// Keys by group for the `?` list: up to three for each action, with
/// examples of a count, a move after an operator and a `:` command.
export function keyList(): [Group, [string, string][]][] {
  return GROUPS.map((group) => {
    const pairs: [string, string][] = [];
    for (const i of ACTIONS.filter((a) => a.group === group)) {
      pairs.push([i.keys.slice(0, 3).map((k) => shown(i.action, k)).join("  "), i.label]);
      if (i.action === "down") pairs.push(["5j", "Down 5 items"]);
      if (i.action === "paste") pairs.push(["yj", "Copy this and the next"], ["dG", "Cut to the last item"]);
      if (i.action === "command_line") pairs.push([":cd", "Go to a folder"], [":fix", "Tell us what to fix"]);
    }
    return [group, pairs];
  });
}
