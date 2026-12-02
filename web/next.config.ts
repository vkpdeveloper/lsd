import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  // A plain folder of files (`out/`), so it can be hosted anywhere.
  output: "export",
  turbopack: {
    rules: {
      "*.css": {
        loaders: ["@tailwindcss/turbopack"],
        as: "*.css",
      },
    },
  },
};

export default nextConfig;
