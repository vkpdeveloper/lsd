// Plain values, kept out of the client components so the server-rendered page
// can read them too.
export const INSTALL = {
  unix: "curl -fsSL https://lsd.today/install.sh | sh",
  windows: "irm https://lsd.today/install.ps1 | iex",
};
export type Os = keyof typeof INSTALL;
export const RELEASES = "https://github.com/vkpdeveloper/lsd/releases/latest";
