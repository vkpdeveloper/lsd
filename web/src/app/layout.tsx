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

const title = "LSD: a terminal file manager, like Finder with vim keys";
const description =
  "lsd is a free terminal file manager for macOS, Linux and Windows, like Finder with vim keys: thumbnails, previews, Quick Look, tabs and undo. Try it in your browser.";
const image = {
  url: "/social-preview.png",
  width: 1200,
  height: 630,
  alt: "lsd, a Finder window in your terminal, showing a folder as icons with a sidebar and tabs",
};

export const metadata: Metadata = {
  // Gives shared links a full address for their preview picture.
  metadataBase: new URL("https://lsd.today"),
  title,
  description,
  applicationName: "lsd",
  // www.lsd.today serves the same page, so say which address is the real one.
  alternates: { canonical: "/" },
  openGraph: { title, description, type: "website", url: "/", siteName: "lsd", locale: "en_US", images: [image] },
  twitter: { card: "summary_large_image", title, description, images: [image] },
};

export const viewport: Viewport = { themeColor: "#0b0a10", colorScheme: "dark" };

export default function RootLayout({ children }: LayoutProps<"/">) {
  return (
    <html lang="en" className={`${openMono.variable} antialiased`}>
      <body>{children}</body>
    </html>
  );
}
