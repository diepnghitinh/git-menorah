// File list as a tree: directories with a single child directory are merged into one row
// ("src/auth"), generated files and lockfiles go to a group of their own at the end. Pure (no DOM).

const LOCK_RE = /(^|\/)(package-lock\.json|npm-shrinkwrap\.json|pnpm-lock\.yaml|yarn\.lock|bun\.lockb?|Cargo\.lock|go\.sum|composer\.lock|Gemfile\.lock|poetry\.lock|uv\.lock|Pipfile\.lock|flake\.lock|Podfile\.lock|pubspec\.lock|gradle\.lockfile|packages\.lock\.json)$/;
const GEN_RE = /(^|\/)(dist|build|out|\.next|coverage|__snapshots__|vendor)\/|\.(min\.(js|css)|map|snap|pb\.go|g\.dart|generated\.[a-z]+)$/;
const MANIFEST_RE = /(^|\/)(package\.json|Cargo\.toml|go\.mod|pyproject\.toml|requirements[^/]*\.txt|Pipfile|Gemfile|composer\.json|pom\.xml|build\.gradle(\.kts)?|Podfile|pubspec\.yaml|[^/]+\.csproj)$/;

export const isLockfile = (p) => LOCK_RE.test(p);
// The server's `generated` flag wins when it is there; this is the fallback for the same idea.
export const isGenerated = (p) => LOCK_RE.test(p) || GEN_RE.test(p);
export const isDependencyFile = (p) => LOCK_RE.test(p) || MANIFEST_RE.test(p);

const cmp = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

// files: [{ path, generated?, … }] → rows in display order:
//   { dir: 'src/auth', depth } | { file, name, depth } | { group: 'generated' }
// `flat` lists full paths without directories.
export function treeRows(files, { flat = false } = {}) {
  const main = files.filter((f) => !f.generated), gen = files.filter((f) => f.generated);
  const rows = flat ? flatRows(main) : nested(main);
  if (gen.length) {
    rows.push({ group: 'generated', count: gen.length });
    for (const f of [...gen].sort((a, b) => cmp(a.path, b.path))) rows.push({ file: f, name: f.path, depth: 0, generated: true });
  }
  return rows;
}

function flatRows(files) {
  return [...files].sort((a, b) => cmp(a.path, b.path)).map((f) => ({ file: f, name: f.path, depth: 0 }));
}

function nested(files) {
  const root = { dirs: new Map(), files: [] };
  for (const f of files) {
    const parts = f.path.split('/');
    let node = root;
    for (let i = 0; i < parts.length - 1; i++) {
      let next = node.dirs.get(parts[i]);
      if (!next) node.dirs.set(parts[i], next = { dirs: new Map(), files: [] });
      node = next;
    }
    node.files.push({ file: f, name: parts[parts.length - 1] });
  }
  const rows = [];
  const walk = (node, prefix, depth) => {
    for (const name of [...node.dirs.keys()].sort(cmp)) {
      let label = name, d = node.dirs.get(name);
      // merge chains: a/ → b/ → c/ with nothing else inside becomes "a/b/c"
      while (!d.files.length && d.dirs.size === 1) {
        const [k, v] = d.dirs.entries().next().value;
        label += '/' + k;
        d = v;
      }
      const path = prefix + label;
      rows.push({ dir: label, path, depth });
      walk(d, path + '/', depth + 1);
    }
    for (const x of node.files.sort((a, b) => cmp(a.name, b.name))) rows.push({ file: x.file, name: x.name, depth });
  };
  walk(root, '', 0);
  return rows;
}
