// Loaded into the editor server of restore.mjs (NODE_OPTIONS --require). While the file $SLOW_SETTINGS
// exists, a read of a folder's .vscode/settings.json waits for the milliseconds in it, or fails
// when it says `fail`. Every other file is read as usual.
const fs = require("node:fs");
const { syncBuiltinESMExports } = require("node:module");

const { readFileSync } = fs;
function rule(file) {
  if (!/\.vscode\/settings\.json$/.test(String(file))) return null;
  try {
    return readFileSync(process.env.SLOW_SETTINGS, "utf8").trim() || null;
  } catch {
    return null;
  }
}
const failure = () => Object.assign(new Error("EIO: i/o error, read"), { code: "EIO", errno: -5, syscall: "read" });

for (const name of ["readFile", "open"]) {
  const plain = fs[name];
  fs[name] = function (file, ...rest) {
    const held = rule(file);
    if (!held) return plain.call(fs, file, ...rest);
    if (held === "fail") return void setImmediate(() => rest.at(-1)(failure()));
    setTimeout(() => plain.call(fs, file, ...rest), Number(held));
  };
  const promised = fs.promises[name];
  fs.promises[name] = async function (file, ...rest) {
    const held = rule(file);
    if (held === "fail") throw failure();
    if (held) await new Promise((done) => setTimeout(done, Number(held)));
    return promised.call(fs.promises, file, ...rest);
  };
}
syncBuiltinESMExports();
