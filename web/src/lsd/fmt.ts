// Sizes and dates the way Finder, and so lsd, writes them.

export function size(bytes: number): string {
  if (bytes === 0) return "Zero bytes";
  if (bytes === 1) return "1 byte";
  if (bytes < 1000) return `${bytes} bytes`;
  if (bytes < 1e6) return `${Math.round(bytes / 1e3)} KB`;
  if (bytes < 1e9) return `${(bytes / 1e6).toFixed(1)} MB`;
  return `${(bytes / 1e9).toFixed(2)} GB`;
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

const dayNumber = (d: Date): number =>
  Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() / 86_400_000);

/// "Today, 10:41 PM", "Yesterday, 9:03 AM", otherwise "26 Nov 2026, 10:41 PM".
export function date(ms: number, now: number): string {
  const t = new Date(ms);
  const hour = t.getHours() % 12 || 12;
  const half = t.getHours() < 12 ? "AM" : "PM";
  const time = `${hour}:${String(t.getMinutes()).padStart(2, "0")} ${half}`;
  const days = dayNumber(new Date(now)) - dayNumber(t);
  if (days === 0) return `Today, ${time}`;
  if (days === 1) return `Yesterday, ${time}`;
  return `${t.getDate()} ${MONTHS[t.getMonth()]} ${t.getFullYear()}, ${time}`;
}

export const items = (n: number): string => (n === 1 ? "1 item" : `${n} items`);

/// The day alone, for the facts under a preview: "Today", "3 Oct 2026".
export function day(ms: number, now: number): string {
  const t = new Date(ms);
  const days = dayNumber(new Date(now)) - dayNumber(t);
  if (days === 0) return "Today";
  if (days === 1) return "Yesterday";
  return `${t.getDate()} ${MONTHS[t.getMonth()]} ${t.getFullYear()}`;
}
