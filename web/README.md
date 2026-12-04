# lsd website

The landing page for lsd. One static page: a headline, an lsd you can use in
the browser, and the install command.

## Build

```sh
bun install
bun run build      # writes the site to out/
```

`out/` is plain files. Put it on any static host. To look at it locally:

```sh
bunx serve out
```

`bun run dev` starts the dev server. `bun run typecheck` and `bun run lint`
check the code.

The site lives at [lsd.today](https://lsd.today), on Vercel. `vercel.json`
serves `install.sh` and `uninstall.sh`, and Windows' `install.ps1` and
`uninstall.ps1`, from the repository's `main` branch at `lsd.today`, for
example `lsd.today/install.sh`, so the install commands stay short.

## The demo

`src/lsd/` is a small copy of lsd written for the browser. It draws to a grid
of cells the way the real one draws to a terminal, on a pretend disk that
lives in memory.

| File | What it holds |
| --- | --- |
| `fs.ts` | The pretend disk and everything on it |
| `keymap.ts` | lsd's default keys, copied from `src/tui/keymap.rs` |
| `app.ts` | State and what each key and click does |
| `draw.ts` | Every screen, drawn into the cell grid |
| `buffer.ts` | The cell grid |
| `pictures.ts` | The pictures and file icons, as SVG |
| `highlight.ts` | Colors for code and Markdown |
| `trip.ts` | Tracks what the visitor has tried, and turns the page's colors |
| `lsd.ts` | The one instance the page talks to |

`src/components/terminal.tsx` puts the grid on the page and feeds it keys,
clicks and touches. The demo itself talks to no network, and `:fix` only shows
a message.

When lsd's keys or screens change, change them here too: the demo does not
read the Rust source.

## Analytics

The site counts its visitors with PostHog (`src/lib/analytics.ts`), in the
same project as the lsd program's own counts, under event names of its own.
The token is the repository's `POSTHOG_KEY` secret and the host its
`POSTHOG_HOST`, so the build that publishes the site passes those in:

```sh
NEXT_PUBLIC_POSTHOG_PROJECT_TOKEN="$POSTHOG_KEY" NEXT_PUBLIC_POSTHOG_HOST="$POSTHOG_HOST" bun run build
```

Without a host, the US one is used. A local build or `bun run dev` with no
token sends nothing.

| Event | Sent when | Labels |
| --- | --- | --- |
| `$pageview`, `$pageleave` | The page is opened and left | PostHog's own |
| `install_copied` | The install command is copied | `place`: top or bottom. `how`: button or selection. `os`: unix or windows |
| `download_clicked` | A link to the releases is clicked | `place` |
| `github_clicked` | A link to the repository is clicked | `place` |
| `demo_used` | Something is done in the demo for the first time on a visit | `what`: `view:list`, `quicklook`, `trash` and so on |
| `demo_try_clicked` | A "Things to try" button is pressed | `label` |

Unique visitors with `install_copied` over unique visitors with `$pageview` is
the share of people who copied the command.

Events are fixed names with fixed labels. Nothing typed into the demo is sent.
`:fix` sends nothing, not even a count. No person profile is made, the visitor
id is kept in the browser's storage with no cookies, and a browser with Do Not
Track on never loads PostHog. PostHog also drops visits from known bots.

Clicks are not swept up wholesale (`autocapture` is off). Session replay is
always off, since a recording would carry what was typed in the demo.
Heatmaps and web vitals follow the PostHog project's own settings.

## Colors and motion

Two numbers on `:root` drive every color: `--hue` and `--trip`. Each new thing
a visitor tries in the demo turns the hue and raises the trip. Quitting lsd
sets the trip to zero and the page goes gray. Nothing loops: effects run once
after an action and stop, and `prefers-reduced-motion` turns them off.

The terminal uses lsd's own theme rules (`src/tui/theme.rs`) on a palette made
from the page's colors.

## Font

OpenMono by Anomaly, under the SIL Open Font License 1.1. The three weights in
use are in `src/fonts/` with the license beside them, and the license is also
served at `/OFL.txt`.

Some symbols in OpenMono are two cells wide (arrows, `●`, `…`). The terminal
sets them smaller so they fit one cell. See `.wide` and `.dots` in
`src/app/globals.css`.
