import { Headline } from "@/components/headline";
import { Install, RELEASES } from "@/components/install";
import { Keypad } from "@/components/keypad";
import { Logo, Rings } from "@/components/logo";
import { Out } from "@/components/out";
import { Terminal } from "@/components/terminal";
import { Tries } from "@/components/tries";

const REPO = "https://github.com/vkpdeveloper/lsd";

const EFFECTS: [title: string, body: string][] = [
  ["You stop opening Finder", "Icons, list, columns and gallery, with a sidebar, tabs and a preview pane."],
  ["You see pictures in a terminal", "Thumbnails and Quick Look for images, colored code, Markdown and diffs."],
  ["Mistakes wear off", "u undoes a move, a rename or a trip to the Trash. The Trash has Put Back."],
  ["Zips open like folders", "Step into an archive, look around, copy things out."],
  ["Spreadsheets seem reasonable", "CSV files open as tables you can sort and edit. SQLite gets a SQL editor."],
  ["You notice git everywhere", "A badge by each changed file, and its diff one key away."],
  ["Distance stops mattering", "Servers from your ssh config sit in the sidebar. T copies to any of them."],
  ["Your disk feels lighter", "See what fills it, pick the junk, clear it."],
  ["Your hands stay home", "Vim keys by default, and every one is yours to change. The mouse works too."],
];

const PRINTS: [command: string, does: string][] = [
  ["lsd -p", "print the icon view of this folder"],
  ["lsd -l ~/Downloads", "the list view: date modified, size, kind"],
  ["lsd -T -L 2", "a tree, two levels deep"],
  ["lsd -g photos/", "a gallery: a large preview of each item"],
  ["lsd --df", "what fills the disk, and what can be cleared"],
];

const wrap = "mx-auto w-full max-w-[1180px] px-3 sm:px-8";

export default function Home() {
  return (
    // The rings behind the headline hang off the right edge. Clipping here,
    // on a real box, is what keeps a phone from panning sideways to them.
    <div className="overflow-x-clip">
      <header className={`${wrap} flex items-center justify-between py-5`}>
        <a href="#top" aria-label="lsd">
          <Logo className="h-7 w-auto" />
        </a>
        <nav className="flex gap-5 text-sm text-muted">
          <Out className="link" href={REPO} event="github_clicked" place="header">
            GitHub
          </Out>
          <Out className="link" href={RELEASES} event="download_clicked" place="header">
            Download
          </Out>
        </nav>
      </header>

      <main id="top">
        <section className={`${wrap} relative pt-10 pb-14 sm:pt-16 sm:pb-20`}>
          <Rings />
          <Headline />
          <p className="mt-10 max-w-[46rem] text-base leading-relaxed sm:mt-12 sm:text-lg">
            LSD is <code className="text-hot">ls</code> + display: a Finder window inside your terminal, and the best
            file manager ever built for one. It comes in tabs.
          </p>
          <div className="mt-8 max-w-[48rem]">
            <Install place="top" />
            <p className="mt-3 text-sm text-muted">
              macOS on Apple silicon and Intel, Linux on x86_64 and ARM. Or{" "}
              <Out className="link underline" href={RELEASES} event="download_clicked" place="top">
                download a build
              </Out>
              .
            </p>
          </div>
        </section>

        <section id="try" className={`${wrap} pb-16 sm:pb-24`}>
          <h2 className="heading">Try it before you take it</h2>
          <p className="mt-3 mb-6 max-w-[46rem] text-muted">
            This is lsd on a pretend disk. Same keys, same mouse, and nothing here can touch your files. Click or tap
            it, then press <kbd>?</kbd>
          </p>
          <Terminal />
          <Keypad />
          <h3 className="mt-8 mb-3 text-sm text-muted">Things to try</h3>
          <Tries />
        </section>

        <section className={`${wrap} pb-16 sm:pb-24`}>
          <h2 className="heading">Side effects</h2>
          <ul className="mt-8 grid gap-x-10 gap-y-8 sm:grid-cols-2 lg:grid-cols-3">
            {EFFECTS.map(([title, body], i) => (
              <li key={title} className="effect" style={{ "--n": i } as React.CSSProperties}>
                <h3 className="font-bold">{title}</h3>
                <p className="mt-1.5 text-sm leading-relaxed text-muted">{body}</p>
              </li>
            ))}
          </ul>
        </section>

        <section className={`${wrap} pb-16 sm:pb-24`}>
          <h2 className="heading">
            It still does <code className="text-hot">ls</code>
          </h2>
          <p className="mt-3 mb-6 max-w-[46rem] text-muted">
            Give it a flag or pipe it somewhere and it prints, with thumbnails, then gets out of the way.
          </p>
          <dl className="prints">
            {PRINTS.map(([command, does]) => (
              <div key={command}>
                <dt>
                  <span aria-hidden>$ </span>
                  {command}
                </dt>
                <dd>{does}</dd>
              </div>
            ))}
          </dl>
        </section>

        <section className={`${wrap} pb-20 sm:pb-28`}>
          <h2 className="heading">The first one is free</h2>
          <p className="mt-3 mb-6 text-muted">So are the rest. MIT licensed.</p>
          <div className="max-w-[48rem]">
            <Install place="bottom" />
          </div>
        </section>
      </main>

      <footer className={`${wrap} flex flex-wrap gap-x-6 gap-y-2 border-t border-line py-6 text-sm text-muted`}>
        <Out className="link" href={REPO} event="github_clicked" place="footer">
          GitHub
        </Out>
        <Out className="link" href={RELEASES} event="download_clicked" place="footer">
          Releases
        </Out>
        <a className="link" href={`${REPO}/blob/main/LICENSE`}>
          MIT license
        </a>
        <span>
          Set in{" "}
          <a className="link underline" href="/OFL.txt">
            OpenMono
          </a>
        </span>
        <span>Visits are counted, with no names and no cookies</span>
      </footer>
    </div>
  );
}
