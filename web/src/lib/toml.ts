/**
 * Line-level edits to quark.toml for the few keys the dashboard owns ([update] auto/channel, [dashboard] origins).
 * Everything else in the file, comments and layout included, is left byte for byte as it was. Shapes this can't edit
 * safely (dotted keys, inline tables, multi-line values) are reported instead of guessed at.
 */

const HEADER = /^\s*\[\s*([A-Za-z0-9_.-]+)\s*\]\s*(#.*)?$/;
const ANY_HEADER = /^\s*\[\[?/;

interface TableSpan {
  /** Index of the header line, or -1 when the table doesn't exist. */
  header: number;
  /** Index one past the table's last line. */
  end: number;
}

function findTable(lines: string[], table: string): TableSpan | "ambiguous" {
  let header = -1;
  for (let i = 0; i < lines.length; i++) {
    const m = HEADER.exec(lines[i]!);
    if (m && m[1] === table) {
      if (header !== -1) return "ambiguous";
      header = i;
    }
  }
  const dotted = new RegExp(`^\\s*${table.replace(/[.]/g, "\\.")}\\s*(\\.|=)`);
  let inRoot = true;
  for (const l of lines) {
    if (ANY_HEADER.test(l)) inRoot = false;
    if (inRoot && dotted.test(l)) return "ambiguous";
    if (new RegExp(`^\\s*\\[\\s*${table.replace(/[.]/g, "\\.")}\\.`).test(l)) return "ambiguous";
  }
  if (header === -1) return { header: -1, end: lines.length };
  let end = lines.length;
  for (let i = header + 1; i < lines.length; i++) {
    if (ANY_HEADER.test(lines[i]!)) {
      end = i;
      break;
    }
  }
  return { header, end };
}

function keyLine(key: string) {
  return new RegExp(`^(\\s*)${key}\\s*=\\s*(.*)$`);
}

/** Strips a trailing comment that isn't inside a string. */
function valuePart(rest: string): string {
  let inStr: string | null = null;
  for (let i = 0; i < rest.length; i++) {
    const c = rest[i]!;
    if (inStr) {
      if (c === "\\" && inStr === '"') i++;
      else if (c === inStr) inStr = null;
    } else if (c === '"' || c === "'") inStr = c;
    else if (c === "#") return rest.slice(0, i).trim();
  }
  return rest.trim();
}

export type TomlRead = { found: true; raw: string } | { found: false } | { unsupported: true };

export function readKey(text: string, table: string, key: string): TomlRead {
  const lines = text.split("\n");
  const span = findTable(lines, table);
  if (span === "ambiguous") return { unsupported: true };
  if (span.header === -1) return { found: false };
  const re = keyLine(key);
  for (let i = span.header + 1; i < span.end; i++) {
    const m = re.exec(lines[i]!);
    if (m) {
      const raw = valuePart(m[2]!);
      if (raw.startsWith("[") && !balanced(raw)) return { unsupported: true };
      if (raw.startsWith('"""') || raw.startsWith("'''") || raw.startsWith("{")) return { unsupported: true };
      return { found: true, raw };
    }
  }
  return { found: false };
}

function balanced(raw: string): boolean {
  let depth = 0;
  let inStr: string | null = null;
  for (let i = 0; i < raw.length; i++) {
    const c = raw[i]!;
    if (inStr) {
      if (c === "\\" && inStr === '"') i++;
      else if (c === inStr) inStr = null;
    } else if (c === '"' || c === "'") inStr = c;
    else if (c === "[") depth++;
    else if (c === "]") depth--;
  }
  return depth === 0 && !inStr;
}

export function writeKey(text: string, table: string, key: string, value: string): string | null {
  const lines = text.split("\n");
  const span = findTable(lines, table);
  if (span === "ambiguous") return null;
  const current = readKey(text, table, key);
  if ("unsupported" in current) return null;
  if (span.header === -1) {
    const trimmed = text.replace(/\n*$/, "");
    return `${trimmed}${trimmed ? "\n\n" : ""}[${table}]\n${key} = ${value}\n`;
  }
  const re = keyLine(key);
  for (let i = span.header + 1; i < span.end; i++) {
    const m = re.exec(lines[i]!);
    if (m) {
      const rest = m[2]!;
      const raw = valuePart(rest);
      const comment = rest.slice(rest.indexOf(raw) + raw.length);
      lines[i] = `${m[1]}${key} = ${value}${comment}`;
      return lines.join("\n");
    }
  }
  let at = span.end;
  while (at > span.header + 1 && lines[at - 1]!.trim() === "") at--;
  lines.splice(at, 0, `${key} = ${value}`);
  return lines.join("\n");
}

export function tomlString(s: string): string {
  return JSON.stringify(s);
}

export function parseString(raw: string): string | null {
  const m = /^"((?:[^"\\]|\\.)*)"$/.exec(raw) ?? /^'([^']*)'$/.exec(raw);
  if (!m) return null;
  try {
    return raw.startsWith('"') ? (JSON.parse(raw) as string) : m[1]!;
  } catch {
    return null;
  }
}

export function parseStringArray(raw: string): string[] | null {
  if (!raw.startsWith("[") || !raw.endsWith("]")) return null;
  const inner = raw.slice(1, -1).trim();
  if (!inner) return [];
  const out: string[] = [];
  const re = /\s*("(?:[^"\\]|\\.)*"|'[^']*')\s*(,|$)/y;
  let pos = 0;
  while (pos < inner.length) {
    re.lastIndex = pos;
    const m = re.exec(inner);
    if (!m) return null;
    const v = parseString(m[1]!);
    if (v === null) return null;
    out.push(v);
    pos = re.lastIndex;
    if (m[2] === "") break;
  }
  return out;
}

export function stringArray(values: string[]): string {
  return `[${values.map(tomlString).join(", ")}]`;
}
