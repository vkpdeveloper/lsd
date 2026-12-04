// Counts for the website, sent to PostHog: page views, and a few named things
// people do here. An event is a fixed name with fixed labels. Nothing typed
// into the demo, and no file name from it, ever goes along.
//
// Only a build that was given a project token sends anything, so `bun run dev`
// and a plain local build stay silent. It goes to the same project as the lsd
// program's own counts, with the same secret as its token (see README.md).

import type { PostHog } from "posthog-js";
import type { Os } from "@/lib/links";

const TOKEN = process.env.NEXT_PUBLIC_POSTHOG_PROJECT_TOKEN;
const HOST = process.env.NEXT_PUBLIC_POSTHOG_HOST || "https://us.i.posthog.com";

let ready: Promise<PostHog> | undefined;

/// Loads PostHog after the page, so it never holds the page up. A browser
/// that asks not to be tracked never loads it at all.
export function start(): void {
  if (!TOKEN || ready || navigator.doNotTrack === "1") return;
  ready = import("posthog-js").then(({ default: posthog }) =>
    posthog.init(TOKEN, {
      api_host: HOST,
      defaults: "2026-08-30",
      // No profile of a person is kept, only events under a random id.
      person_profiles: "identified_only",
      // That id lives in this browser's storage. No cookies.
      persistence: "localStorage",
      // Clicks are counted by name below, not swept up wholesale: a sweep of
      // the demo would be thousands of meaningless clicks on a terminal.
      autocapture: false,
      // A recording would carry what was typed in the demo, whatever the
      // project's own replay setting says.
      disable_session_recording: true,
    }),
  );
}

export type Place = "header" | "top" | "bottom" | "footer";

type Events = {
  /// The install command was copied, with the button or by selecting it.
  install_copied: { place: Place; how: "button" | "selection"; os: Os };
  download_clicked: { place: Place };
  github_clicked: { place: Place };
  /// Something was done in the demo for the first time on this visit:
  /// "view:list", "quicklook", "trash" and so on.
  demo_used: { what: string };
  /// A "Things to try" button was pressed.
  demo_try_clicked: { label: string };
};

export function track<E extends keyof Events>(event: E, props: Events[E]): void {
  void ready?.then((posthog) => posthog.capture(event, props));
}
