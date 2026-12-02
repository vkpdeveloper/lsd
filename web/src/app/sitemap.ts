import type { MetadataRoute } from "next";

export const dynamic = "force-static";

// One page. The date is the day of the build that published it.
export default function sitemap(): MetadataRoute.Sitemap {
  return [{ url: "https://lsd.today/", lastModified: new Date() }];
}
