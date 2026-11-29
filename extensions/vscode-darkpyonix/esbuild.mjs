// Bundles the extension into dist/extension.js (Node extension host, package.json `main`) and
// dist/web/extension.js (web worker extension host, package.json `browser`: persistent terminals
// only, see src/web.ts). Both CommonJS, `vscode` external.
// --e2e also bundles the VS Code integration suite into dist/e2e/suite.js.
import * as esbuild from "esbuild";

const watch = process.argv.includes("--watch");
const e2e = process.argv.includes("--e2e");

const common = {
  bundle: true,
  platform: "node",
  format: "cjs",
  target: "node18",
  external: ["vscode"],
  sourcemap: true,
  logLevel: "info",
};

const web = { ...common, platform: "browser", target: "es2022" };

const builds = [
  { ...common, entryPoints: ["src/extension.ts"], outfile: "dist/extension.js" },
  { ...web, entryPoints: ["src/web.ts"], outfile: "dist/web/extension.js" },
];
if (e2e) {
  builds.push({ ...common, entryPoints: ["test/e2e/suite.ts"], outfile: "dist/e2e/suite.js" });
}

if (watch) {
  for (const b of builds) await (await esbuild.context(b)).watch();
} else {
  await Promise.all(builds.map((b) => esbuild.build(b)));
}
