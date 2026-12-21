import type { KeyEntry } from './types';

export interface TreeNode {
  name: string;
  /** Full prefix without trailing delimiter, e.g. "user:session". '' for root. */
  path: string;
  folders: Map<string, TreeNode>;
  leaves: KeyEntry[];
  /** Number of keys below this node (recursive). */
  count: number;
  sorted?: { folders: TreeNode[]; leaves: KeyEntry[] };
}

export type Row =
  | { kind: 'folder'; id: string; node: TreeNode; depth: number; expanded: boolean }
  | { kind: 'key'; id: string; key: KeyEntry; label: string; depth: number };

const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

function newNode(name: string, path: string): TreeNode {
  return { name, path, folders: new Map(), leaves: [], count: 0 };
}

/** Build a multi-level tree by splitting key names on `delim`. O(n · depth). */
export function buildTree(keys: KeyEntry[], delim: string): TreeNode {
  const root = newNode('', '');
  for (const k of keys) {
    root.count++;
    if (!delim || !k.name.includes(delim)) {
      root.leaves.push(k);
      continue;
    }
    const parts = k.name.split(delim);
    let node = root;
    let path = '';
    for (let i = 0; i < parts.length - 1; i++) {
      path = i === 0 ? parts[0] : path + delim + parts[i];
      let child = node.folders.get(parts[i]);
      if (!child) {
        child = newNode(parts[i], path);
        node.folders.set(parts[i], child);
      }
      child.count++;
      node = child;
    }
    node.leaves.push(k);
  }
  return root;
}

function sortedOf(node: TreeNode) {
  if (!node.sorted) {
    node.sorted = {
      folders: [...node.folders.values()].sort((a, b) => cmp(a.name, b.name)),
      leaves: [...node.leaves].sort((a, b) => cmp(a.name, b.name)),
    };
  }
  return node.sorted;
}

/** Visible rows for the current expansion state. Only expanded subtrees are walked. */
export function flattenTree(root: TreeNode, expanded: Set<string>, delim: string): Row[] {
  const rows: Row[] = [];
  const walk = (node: TreeNode, depth: number) => {
    const { folders, leaves } = sortedOf(node);
    for (const f of folders) {
      const open = expanded.has(f.path);
      rows.push({ kind: 'folder', id: 'f\u0000' + f.path, node: f, depth, expanded: open });
      if (open) walk(f, depth + 1);
    }
    for (const k of leaves) {
      const label = node.path ? k.name.slice(node.path.length + delim.length) : k.name;
      rows.push({ kind: 'key', id: 'k\u0000' + k.name, key: k, label, depth });
    }
  };
  walk(root, 0);
  return rows;
}

export function flatRows(keys: KeyEntry[]): Row[] {
  const sorted = [...keys].sort((a, b) => cmp(a.name, b.name));
  return sorted.map((k) => ({ kind: 'key', id: 'k\u0000' + k.name, key: k, label: k.name, depth: 0 }));
}

/** All key names under a folder (recursive). */
export function collectKeys(node: TreeNode, out: string[] = []): string[] {
  for (const k of node.leaves) out.push(k.name);
  for (const f of node.folders.values()) collectKeys(f, out);
  return out;
}

/** All folder paths under (and including) a node — for "expand all". */
export function collectFolderPaths(node: TreeNode, out: string[] = []): string[] {
  if (node.path) out.push(node.path);
  for (const f of node.folders.values()) collectFolderPaths(f, out);
  return out;
}

/** How many selected keys sit under each folder path. O(selected · depth). */
export function selectedCountByFolder(selected: Set<string>, delim: string): Map<string, number> {
  const counts = new Map<string, number>();
  if (!delim || selected.size === 0) return counts;
  for (const name of selected) {
    let idx = name.indexOf(delim);
    while (idx !== -1) {
      const p = name.slice(0, idx);
      counts.set(p, (counts.get(p) ?? 0) + 1);
      idx = name.indexOf(delim, idx + delim.length);
    }
  }
  return counts;
}
