// Resolve sibling imports in source order for CSS contract tests, including jsdom.
export async function readCss(relative: string): Promise<string> {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  function load(path: string): string {
    const css: string = fs.readFileSync(path, "utf8");
    const directory = path.slice(0, path.lastIndexOf("/") + 1);
    return css.replace(/^@import "\.\/([^"]+\.css)";/gm, (_, file) => load(directory + file));
  }
  return load("src/" + relative);
}
