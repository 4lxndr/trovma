// Writes latest.json for the updater from the signed files in a folder.
//   node scripts/manifest.mjs <folder> <version> <releases-url>
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [folder, version, releases] = process.argv.slice(2);
const TARGETS = {
  "darwin-aarch64": "_aarch64.app.tar.gz",
  "darwin-x86_64": "_x86_64.app.tar.gz",
  "linux-x86_64": ".AppImage",
  "windows-x86_64": "-setup.exe",
};
const files = readdirSync(folder);
const platforms = Object.fromEntries(Object.entries(TARGETS).map(([target, ending]) => {
  const file = files.find((f) => f.endsWith(ending));
  // a missing entry would silently cut that system off from updates
  if (!file || !files.includes(`${file}.sig`)) throw new Error(`${target}: file or signature missing`);
  const signature = readFileSync(join(folder, `${file}.sig`), "utf8");
  return [target, { url: `${releases}/download/v${version}/${file}`, signature }];
}));
writeFileSync(join(folder, "latest.json"), JSON.stringify({ version, pub_date: new Date().toISOString(), platforms }, null, 2) + "\n");
