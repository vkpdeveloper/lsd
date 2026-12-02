import type { Metadata, Viewport } from "next";
import localFont from "next/font/local";
import "./globals.css";

// OpenMono, by Anomaly, under the SIL Open Font License (src/fonts/OFL.txt).
// The whole site is set in it, so there is no second family to fall back to:
// only the browser's own monospace, for the moment before it loads.
const openMono = localFont({
  src: [
    { path: "../fonts/OpenMono-Regular.woff2", weight: "400", style: "normal" },
    { path: "../fonts/OpenMono-Bold.woff2", weight: "700", style: "normal" },
    { path: "../fonts/OpenMono-Black.woff2", weight: "900", style: "normal" },
  ],
  variable: "--font-open-mono",
  display: "swap",
  fallback: ["ui-monospace", "monospace"],
  adjustFontFallback: false,
});

const title = "LSD: a Finder window in your terminal";
const description =
  "lsd is ls + display: a terminal file manager for macOS and Linux with vim keys, pictures, previews, undo and a Trash with Put Back. Try it right in your browser.";

// Set SITE_URL when building for a real domain, so shared links get a
// full address for their preview picture.
const site = process.env.SITE_URL;

export const metadata: Metadata = {
  metadataBase: site ? new URL(site) : undefined,
  title,
  description,
  openGraph: { title, description, type: "website", images: ["/social-preview.png"] },
  twitter: { card: "summary_large_image", title, description, images: ["/social-preview.png"] },
};

export const viewport: Viewport = { themeColor: "#0b0a10", colorScheme: "dark" };

export default function RootLayout({ children }: LayoutProps<"/">) {
  return (
    <html lang="en" className={`${openMono.variable} antialiased`}>
      <body>{children}</body>
    </html>
  );
}
