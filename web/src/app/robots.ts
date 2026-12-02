import type { MetadataRoute } from "next";

// The site is a static export, so this is written to out/robots.txt once.
export const dynamic = "force-static";

// Everyone may read everything, search engines and AI crawlers alike.
export default function robots(): MetadataRoute.Robots {
  return {
    rules: { userAgent: "*", allow: "/" },
    sitemap: "https://lsd.today/sitemap.xml",
  };
}
