// The model behind the Symbol Chooser and the Footprint Chooser (`SYMBOL_CHOOSER_FRAME`, `FOOTPRINT_CHOOSER_FRAME`, both a `LIB_TREE` over a
// `LIB_TREE_MODEL_ADAPTER`): what they list, in what order, what a search keeps, what is selected when they open. Pure, so every rule is unit tested
// without a browser or a server. The components are components/chooser/LibChooser.tsx and the two dialogs; the data is api/libraryChooserClient.ts.
//
// Ported from common/lib_tree_model.cpp (`LIB_TREE_NODE::Compare`, `UpdateScore`, `AssignIntrinsicRanks`), common/lib_tree_model_adapter.cpp
// (`UpdateSearchString`, `showResults`, `GetChildren`: a node with no score is hidden), common/eda_pattern_match.cpp (`EDA_COMBINED_MATCHER::ScoreTerms`,
// CTX_LIBITEM: the regular-expression, wildcard, relational and substring matchers), eeschema/lib_symbol.cpp (`cacheSearchTerms`), common/footprint_info.cpp (`FOOTPRINT_INFO::GetSearchTerms`),
// eeschema/symbol_chooser_frame.cpp and pcbnew/footprint_chooser_frame.cpp (`AddSymbolToHistory`: 8 recent; `filterFootprint`), commit 8303b2ad.
//
// The installed libraries are searched on the server (crates/cli/src/library_search.rs scores the same way: the two tests share their cases); the
// groups the browser already holds -- recently used, already placed, the project's own -- are scored here.

// ---------------------------------------------------------------------------------------------------------------------------------- matching

import { WxRegex } from "./wxRegex";

/** One searchable text of an item with its weight (`SEARCH_TERM`), normalized the way `ScoreTerms` does: lower case, trimmed, at most 1000 characters. */
export interface SearchTerm {
  text: string;
  weight: number;
}

export function searchTerm(text: string, weight: number): SearchTerm {
  let t = text.trim().toLowerCase();
  if ([...t].length > 1000) t = [...t].slice(0, 1000).join("");
  return { text: t, weight };
}

/** `EDA_PATTERN_MATCH_RELATIONAL`'s relations; `any` is a word whose value is not typed yet (`voltage>`). */
type Relation = "lt" | "le" | "eq" | "ge" | "gt" | "any";

/** `EDA_PATTERN_MATCH_RELATIONAL`: the key, the relation and the value (its unit's multiplier applied). */
export interface Relational {
  key: string;
  relation: Relation;
  value: number;
}

/**
 * One word of the query (`EDA_COMBINED_MATCHER`, CTX_LIBITEM): the lower-case word (`UpdateSearchString` lowers every word) and the matchers whose `SetPattern`
 * took it, in KiCad's order -- `EDA_PATTERN_MATCH_REGEX` (a word written `/re/` or `^re$`), `EDA_PATTERN_MATCH_WILDCARD` (`*` / `?`, searched anywhere in a
 * term; for a word with neither it finds what the substring finds, so it is kept only for a word that has one), `EDA_PATTERN_MATCH_RELATIONAL`
 * (`voltage>3.3`) and `EDA_PATTERN_MATCH_SUBSTR`, which takes every word.
 */
export interface Matcher {
  pattern: string;
  /** The pieces between `*`; `null` is `?`. Empty for a plain word. */
  segments: (string | null)[][];
  leadingStar: boolean;
  wild: boolean;
  /**
   * `EDA_PATTERN_MATCH_REGEX`: compiled as `wxRegEx::Compile( pattern, wxRE_ADVANCED )` is under wxWidgets 3.2 -- PCRE2 after wxWidgets' metasyntax
   * conversion -- by kicad-port/wxRegex.ts, the port of the server's engine (`eda_model::wx_regex`, `Flavor::Advanced`; UI-LEFT-2 LL4). A pattern it refuses
   * is a matcher not added, as wxRegEx's refusal is.
   */
  regex: WxRegex | null;
  relational: Relational | null;
}

/** `EDA_PATTERN_MATCH_RELATIONAL::m_units`, by the lower-case unit. */
const UNITS: Readonly<Record<string, number>> = {
  p: 1e-12,
  n: 1e-9,
  u: 1e-6,
  m: 1e-3,
  "": 1,
  k: 1e3,
  meg: 1e6,
  g: 1e9,
  t: 1e12,
  ki: 1024,
  mi: 1048576,
  gi: 1073741824,
  ti: 1099511627776,
};

/** `EDA_PATTERN_MATCH_RELATIONAL::SetPattern`'s and `FindOne`'s expressions, compiled `wxRE_ADVANCED` as KiCad's are (PCRE2's ASCII `\w`; kicad-port/wxRegex.ts). */
const RELATIONAL_WORD = WxRegex.compile("^(\\w+)(<|<=|=|>=|>)([-+]?[\\d.]*)(\\w*)$")!;
const RELATIONAL_FIELD = WxRegex.compile("(\\w+)[=:]([-+]?[\\d.]+)(\\w*)")!;

/** A match of `re` in `text`: where it starts (in characters) and each group's text. */
function execGroups(re: WxRegex, text: string): { index: number; groups: string[] } | null {
  const chars = [...text].map((c) => c.codePointAt(0)!);
  const m = re.findAt(chars, 0);
  if (!m) return null;
  const groups: string[] = [];
  for (let g = 0; g <= re.groups; g++) {
    const a = m[2 * g];
    const b = m[2 * g + 1];
    groups.push(a === null || a === undefined || b === null || b === undefined ? "" : String.fromCodePoint(...chars.slice(a, b)));
  }
  return { index: m[0]!, groups };
}

/** `wxString::ToCDouble`: the whole text a number (its characters are `[-+]?[\d.]+` already). */
function toCDouble(text: string): number | null {
  if (text === "") return null;
  const v = Number(text);
  return Number.isFinite(v) ? v : null;
}

/** `EDA_PATTERN_MATCH_RELATIONAL::SetPattern`: the key lowered, an empty value matching any, a value that is no number or a unit not in the table refusing the word. */
export function makeRelational(word: string): Relational | null {
  const m = execGroups(RELATIONAL_WORD, word);
  if (!m) return null;
  const [, key = "", rel = "", val = "", unit = ""] = m.groups;
  const relations: Record<string, Relation> = { "<": "lt", "<=": "le", "=": "eq", ">=": "ge", ">": "gt" };
  let relation = relations[rel];
  if (!relation) return null;
  let value = 0;
  if (val === "") relation = "any";
  else {
    const v = toCDouble(val);
    if (v === null) return null;
    value = v;
  }
  const mult = UNITS[unit.toLowerCase()];
  if (mult === undefined) return null;
  return { key: key.toLowerCase(), relation, value: value * mult };
}

/** `EDA_PATTERN_MATCH_RELATIONAL::FindOne`: the first `key=value[unit]` (or `key:value`) of one token, its key this one's, its value (scaled by a known unit) in the relation. */
function findOneRelational(r: Relational, token: string): number | null {
  if (!token.includes("=") && !token.includes(":")) return null;
  const m = execGroups(RELATIONAL_FIELD, token);
  if (!m) return null;
  const [, key = "", val = "", unit = ""] = m.groups;
  if (key.toLowerCase() !== r.key) return null;
  let parsed = toCDouble(val);
  if (parsed === null) return null;
  const mult = UNITS[unit.toLowerCase()];
  if (mult !== undefined) parsed *= mult;
  const hit =
    r.relation === "lt" ? parsed < r.value : r.relation === "le" ? parsed <= r.value : r.relation === "eq" ? parsed === r.value : r.relation === "ge" ? parsed >= r.value : r.relation === "gt" ? parsed > r.value : true;
  return hit ? m.index : null;
}

/** `EDA_PATTERN_MATCH_RELATIONAL::Find`: the text split on blanks (`wxTOKEN_STRTOK`), the first token with a match; its place in the text. */
export function findRelational(r: Relational, text: string): number | null {
  let offset = 0;
  for (const token of text.split(/[ \t\r\n]/)) {
    if (token !== "") {
      const at = findOneRelational(r, token);
      if (at !== null) return offset + at;
    }
    offset += token.length + 1;
  }
  return null;
}

/** `EDA_PATTERN_MATCH_REGEX::SetPattern`: `^...$` as it is, `/...` less the slashes ("Requiring a '/' on the end means they get no feedback while they type"), else none. */
export function explicitRegex(word: string): WxRegex | null {
  let pattern: string;
  if (word.startsWith("^") && word.endsWith("$")) pattern = word;
  else if (word.startsWith("/")) {
    pattern = word.slice(1);
    if (pattern.endsWith("/")) pattern = pattern.slice(0, -1);
  } else return null; // "For now regular expressions must be explicit"
  return WxRegex.compile(pattern);
}

export function makeMatcher(word: string): Matcher {
  const pattern = word.toLowerCase();
  const wild = pattern.includes("*") || pattern.includes("?");
  const segments = wild
    ? pattern
        .split("*")
        .filter((s) => s !== "")
        .map((s) => [...s].map((c) => (c === "?" ? null : c)))
    : [];
  return { pattern, segments, leadingStar: wild && pattern.startsWith("*"), wild, regex: explicitRegex(pattern), relational: makeRelational(pattern) };
}

function findWild(m: Matcher, text: string): number | null {
  if (m.segments.length === 0) return 0; // only stars: `.*` matches the empty start
  const chars = [...text];
  let from = 0;
  let first: number | null = null;
  for (const seg of m.segments) {
    let at = -1;
    for (let s = from; s + seg.length <= chars.length; s++) {
      if (seg.every((c, k) => c === null || chars[s + k] === c)) {
        at = s;
        break;
      }
    }
    if (at < 0) return null;
    if (first === null) first = at;
    from = at + seg.length;
  }
  return m.leadingStar ? 0 : (first ?? 0);
}

/** Where the word first matches in `text` (0 only when from the first character), or null: `EDA_COMBINED_MATCHER::Find`, the earliest of its matchers. */
export function findIn(m: Matcher, text: string): number | null {
  const found: number[] = [];
  if (m.regex) {
    const r = m.regex.findStart(text);
    if (r !== null) found.push(r);
  }
  if (m.wild) {
    const w = findWild(m, text);
    if (w !== null) found.push(w);
  }
  if (m.relational) {
    const r = findRelational(m.relational, text);
    if (r !== null) found.push(r);
  }
  const plain = text.indexOf(m.pattern);
  if (plain >= 0) found.push(plain);
  return found.length === 0 ? null : Math.min(...found);
}

/** `EDA_COMBINED_MATCHER::ScoreTerms`: an exact term is worth 8 times its weight, a match at its start twice, a match anywhere once. */
export function scoreTerms(m: Matcher, terms: readonly SearchTerm[]): number {
  let score = 0;
  for (const t of terms) {
    if (m.pattern === t.text) score += 8 * t.weight;
    else {
      const at = findIn(m, t.text);
      if (at !== null) score += (at === 0 ? 2 : 1) * t.weight;
    }
  }
  return score;
}

/** The words of a query, at most 100 (`UpdateSearchString`'s `MAX_TERMS`). */
export function parseQuery(query: string): Matcher[] {
  return query
    .split(/\s+/)
    .filter((w) => w !== "")
    .slice(0, 100)
    .map(makeMatcher);
}

/** `LIB_TREE_NODE_ITEM::UpdateScore`: 1 plus the score of every word, or 0 when one of them scores nothing. */
export function scoreItemTerms(matchers: readonly Matcher[], terms: readonly SearchTerm[]): number {
  let total = 1;
  for (const m of matchers) {
    const s = scoreTerms(m, terms);
    if (s === 0) return 0;
    total += s;
  }
  return total;
}

/** `wxToupper` (`towupper`): a character's upper case when it is one character, else the character (`ß` stays `ß`; `toUpperCase` makes it `SS`). */
function upperOne(c: string): string {
  const u = c.toUpperCase();
  return [...u].length === 1 ? u : c;
}

/** `StrNumCmp( a, b, true )`: runs of digits compare as numbers, anything else by upper-case character, the shorter of two equal prefixes first. */
export function naturalCompare(a: string, b: string): number {
  const x = [...a];
  const y = [...b];
  let i = 0;
  let j = 0;
  const isDigit = (c: string | undefined) => c !== undefined && c >= "0" && c <= "9";
  while (i < x.length && j < y.length) {
    if (isDigit(x[i]) && isDigit(y[j])) {
      let n1 = 0n;
      let n2 = 0n;
      while (isDigit(x[i])) n1 = n1 * 10n + BigInt(x[i++]!);
      while (isDigit(y[j])) n2 = n2 * 10n + BigInt(y[j++]!);
      if (n1 !== n2) return n1 < n2 ? -1 : 1;
      continue;
    }
    const u1 = upperOne(x[i]!);
    const u2 = upperOne(y[j]!);
    if (u1 !== u2) return u1 < u2 ? -1 : 1;
    i++;
    j++;
  }
  if (i < x.length) return 1;
  if (j < y.length) return -1;
  return 0;
}

/** `EDA_PATTERN_MATCH_WILDCARD_ANCHORED`: `*` and `?` over the whole text, both lower case already. */
export function wildcardFull(pattern: string, text: string): boolean {
  const p = [...pattern];
  const t = [...text];
  let pi = 0;
  let ti = 0;
  let star = -1;
  let mark = 0;
  while (ti < t.length) {
    if (pi < p.length && p[pi] !== "*" && (p[pi] === "?" || p[pi] === t[ti])) {
      pi++;
      ti++;
    } else if (pi < p.length && p[pi] === "*") {
      star = pi++;
      mark = ti;
    } else if (star >= 0) {
      pi = star + 1;
      ti = ++mark;
    } else return false;
  }
  return p.slice(pi).every((c) => c === "*");
}

// ---------------------------------------------------------------------------------------------------------------------------------------- items

/** What the tree lists for one symbol, footprint or unplaced part. */
export interface ChooserItem {
  /** `Lib:Name`. The Place Footprint chooser's unplaced parts are `ref:R1`. */
  id: string;
  lib: string;
  name: string;
  description: string;
  keywords?: string;
  /** The symbol's Reference prefix ("U", "R"). */
  reference?: string;
  /** The symbol's Value field. */
  value?: string;
  /** The symbol's default footprint. */
  footprint?: string;
  /** How many units a symbol has (a row per unit is offered when more than one). */
  units?: number;
  /** A symbol's pins, a footprint's numbered pads. */
  pins?: number;
  power?: boolean;
  /** The score of the last search (1 plus the words' scores); absent when there was none. */
  score?: number;
  /** A symbol's chooser fields by name (`LIB_TREE_NODE::m_Fields`, `LIB_SYMBOL::GetChooserFields`): what the tree's extra columns show (kicad-port/libTreeColumns.ts). */
  fields?: Readonly<Record<string, string>>;
  /** An HTTP library's part: the category it is listed under (its `LIB_ID`'s sub-library name, UI-LEFT-3 L3-3). */
  sublib?: string;
}

export type ChooserKind = "symbol" | "footprint";

/** `Lib:Name` -> its two halves; a bare name has no library. */
export function splitId(id: string): { lib: string; name: string } {
  const at = id.indexOf(":");
  return at < 0 ? { lib: "", name: id } : { lib: id.slice(0, at), name: id.slice(at + 1) };
}

/** `loadColumnConfig`'s default columns: Item and Description. */
const DEFAULT_SHOWN: readonly string[] = ["Item", "Description"];

/** A symbol's chooser fields (`LIB_SYMBOL::GetChooserFields`): the ones it came with, else what its members say. */
export function chooserFieldsOf(item: ChooserItem): Readonly<Record<string, string>> {
  if (item.fields) return item.fields;
  return { Reference: item.reference ?? "", Value: item.value ?? item.name, Footprint: item.footprint ?? "", Description: item.description, Keywords: item.keywords ?? "" };
}

/**
 * `LIB_SYMBOL::cacheSearchTerms` and, `LIB_TREE_NODE::RebuildSearchTerms`, the value of each chooser field whose column is shown, weight 4 (Description is
 * shown by default); `FOOTPRINT_INFO::GetSearchTerms` for a footprint, which has no chooser fields. An item that came without its fields (a recently used entry
 * kept from before they were sent) has its Description, Value, Reference, Footprint and Keywords from its own members.
 */
export function itemTerms(kind: ChooserKind, item: ChooserItem, shownColumns: readonly string[] = DEFAULT_SHOWN): SearchTerm[] {
  const keywords = item.keywords ?? "";
  const terms = [searchTerm(item.lib, 4), searchTerm(item.name, 8), searchTerm(`${item.lib}:${item.name}`, 16)];
  for (const k of keywords.split(/\s+/)) if (k !== "") terms.push(searchTerm(k, 4));
  terms.push(searchTerm(keywords, 1), searchTerm(item.description, 1));
  if (kind === "symbol") {
    if (item.footprint) terms.push(searchTerm(item.footprint, 1));
    // `LIB_TREE_NODE::RebuildSearchTerms`: `m_Fields` in name order (a `std::map`), each one whose column is shown
    const fields = chooserFieldsOf(item);
    for (const name of Object.keys(fields).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0))) if (shownColumns.includes(name)) terms.push(searchTerm(fields[name]!, 4));
  }
  return terms;
}

/** The items a search keeps, each with its score, in the tree's order within a score (name, naturally); the whole list when the query is empty. */
export function scoreItems(kind: ChooserKind, items: readonly ChooserItem[], query: string, shownColumns: readonly string[] = DEFAULT_SHOWN): ChooserItem[] {
  const matchers = parseQuery(query);
  const out: ChooserItem[] = [];
  for (const item of items) {
    const score = scoreItemTerms(matchers, itemTerms(kind, item, shownColumns));
    if (score > 0) out.push({ ...item, score });
  }
  return out;
}

/** `AddSymbolToHistory`: newest first, no duplicate, at most `max` (8). */
export function addRecent<T extends { id: string }>(list: readonly T[], entry: T, max = 8): T[] {
  return [entry, ...list.filter((e) => e.id !== entry.id)].slice(0, max);
}

// ---------------------------------------------------------------------------------------------------------------------------------------- tree

/** A node of the tree that holds items: a library, or one of the pseudo-libraries ("-- Recently Used --", "-- Already Placed --"). */
export interface ChooserGroup {
  /** The library's nickname, or the pseudo-library's label. The key of the group. */
  lib: string;
  pseudo?: "recent" | "placed" | "extra";
  description?: string;
  /** Not an installed library: the project's own, or a table the design carries. */
  project?: boolean;
  pinned: boolean;
  items: ChooserItem[];
  /** How many items the library holds, when known without loading it. */
  count?: number;
  /** Its items are not loaded yet (an installed library nobody opened): the row can be opened to load them. */
  lazy: boolean;
  /** A sub-library's group ("Nickname - Category"): the library its items are loaded from. */
  source?: string;
  /** The best score of its items, 0 when there was no search. */
  score: number;
}

export const RECENT_LABEL = "-- Recently Used --";
export const PLACED_LABEL = "-- Already Placed --";

/**
 * `LIB_TREE_NODE::Compare` over groups: recently used first, then the other pseudo-libraries, then pinned libraries, then the best score (while a search
 * is on), then the name. Without a search the project's own libraries come before the installed ones, as they do in the library editors' trees.
 */
export function orderGroups(groups: readonly ChooserGroup[], searching: boolean): ChooserGroup[] {
  const rank = (g: ChooserGroup) => (g.pseudo === "recent" ? 0 : g.pseudo === "placed" ? 1 : g.pseudo === "extra" ? 2 : 3);
  return [...groups].sort((a, b) => {
    if (rank(a) !== rank(b)) return rank(a) - rank(b);
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
    if (searching && a.score !== b.score) return b.score - a.score;
    if (!searching && Boolean(a.project) !== Boolean(b.project)) return a.project ? -1 : 1;
    return naturalCompare(a.lib, b.lib);
  });
}

/** An installed library as the chooser lists it: an HTTP library with its categories (`sublibraries`). */
export interface InstalledForChooser {
  name: string;
  description?: string;
  count?: number;
  sublibraries?: readonly { name: string; description: string }[];
}

/**
 * `SYMBOL_TREE_MODEL_ADAPTER::AddLibraries` for a library that `SupportsSubLibraries` (an HTTP library, UI-LEFT-3 L3-3): a library node per sub-library, named
 * "Nickname - Category", described by the category's description -- "Library description (category description)" when the library has one, the nickname in
 * place of an empty category description -- holding the items whose sub-library it is.
 */
export function subLibraryGroups(lib: InstalledForChooser): { name: string; description: string; category: string }[] {
  return (lib.sublibraries ?? []).map((s) => {
    const name = lib.name === "" ? lib.name : `${lib.name} - ${s.name}`;
    const description = lib.description ? `${lib.description} (${s.description === "" ? lib.name : s.description})` : s.description;
    return { name, description, category: s.name };
  });
}

/** The library a group's items are loaded from: a sub-library's own library, else the group's. */
export function sourceLibrary(installed: readonly InstalledForChooser[], group: string): string {
  for (const l of installed) for (const s of subLibraryGroups(l)) if (s.name === group) return l.name;
  return group;
}

export interface ComposeInput {
  kind: ChooserKind;
  query: string;
  /** The recently used items, newest first. */
  recent: readonly ChooserItem[];
  /** Symbols with an instance on the schematic. */
  placed?: readonly ChooserItem[];
  /** The project's own symbols/footprints, and what the design uses: grouped by library here. */
  project?: readonly ChooserItem[];
  /** An extra pseudo-library at the top (Place Footprint: the unplaced parts). */
  extra?: { label: string; items: readonly ChooserItem[] };
  /** The installed libraries; `lazy` until their items are loaded. */
  installed: readonly InstalledForChooser[];
  /** The items of the installed libraries opened so far (no search). */
  loaded: ReadonlyMap<string, readonly ChooserItem[]>;
  /** The server's answer to the search: the libraries with a match and their best items. Null while there is no search. */
  results: readonly { name: string; description?: string; score: number; items: readonly ChooserItem[] }[] | null;
  pinned: ReadonlySet<string>;
  /** The tree's shown columns (Select Columns...): their values are search words of the items the browser scores. */
  shownColumns?: readonly string[];
  /**
   * What Delete and Rename took out of a library (`Lib:Name`, the names endpoints' `deleted`), whose file holds it until the library's Save: listed nowhere.
   * KiCad deletes a footprint's file at once (`FOOTPRINT_EDIT_FRAME::DeleteFootprintFromLibrary`) and a symbol's buffer (`LIB_BUFFER::DeleteBuffer`).
   */
  deleted?: ReadonlySet<string>;
  /** Those of `deleted` a library's file still holds (`in_files`): an unloaded library's count, the index's of its files, is less these only -- a renamed New
   *  footprint that never had a file is not counted there. Left out, every one of `deleted` is taken off. */
  deletedInFiles?: ReadonlySet<string>;
}

/** The count of a library not loaded yet, less its names marked deleted whose file is still there (the index counts its files). */
function unloadedCount(lib: string, count: number | undefined, deleted: ReadonlySet<string> | undefined): number | undefined {
  if (count === undefined || !deleted) return count;
  const gone = [...deleted].filter((d) => d.startsWith(`${lib}:`)).length;
  return Math.max(0, count - gone);
}

/** [`ComposeInput`] less the items it marks deleted (every group; a search's library left with none is dropped). */
function withoutDeletedItems(input: ComposeInput): ComposeInput {
  const gone = input.deleted;
  if (!gone || gone.size === 0) return input;
  const keep = (items: readonly ChooserItem[]) => (items.some((i) => gone.has(i.id)) ? items.filter((i) => !gone.has(i.id)) : items);
  return {
    ...input,
    recent: keep(input.recent),
    placed: input.placed && keep(input.placed),
    project: input.project && keep(input.project),
    extra: input.extra && { label: input.extra.label, items: keep(input.extra.items) },
    loaded: new Map([...input.loaded].map(([lib, items]) => [lib, keep(items)])),
    results: input.results && input.results.map((r) => ({ ...r, items: keep(r.items) })).filter((r) => r.items.length > 0),
  };
}

/**
 * Every group the tree shows. With no query: recently used, already placed, the extra group, the project's libraries and every installed library
 * (its items once loaded). With a query: the groups of the browser, scored and with the items that scored; the installed libraries from the server's
 * answer, in order of their best item; a group with no item left is hidden (`GetChildren` drops a node whose score is 0).
 */
export function composeGroups(given: ComposeInput): ChooserGroup[] {
  const input = withoutDeletedItems(given);
  const { kind, query } = input;
  const searching = parseQuery(query).length > 0;
  const groups: ChooserGroup[] = [];
  const pseudo = (label: string, tag: "recent" | "placed" | "extra", items: readonly ChooserItem[]) => {
    let kept = searching ? scoreItems(kind, items, query, input.shownColumns) : [...items];
    if (items.length === 0 || (searching && kept.length === 0)) return;
    // The recently used are listed by recency and the extra group in the order it was given; the placed ones by name (`std::sort` by `GetLibItemName`).
    if (tag === "placed") kept = [...kept].sort((a, b) => naturalCompare(a.name, b.name));
    // A search sorts every group by score, the order of the list within equal scores (a stable sort).
    if (searching) kept = [...kept].sort((a, b) => (b.score ?? 0) - (a.score ?? 0));
    groups.push({ lib: label, pseudo: tag, pinned: false, items: kept, lazy: false, score: Math.max(0, ...kept.map((i) => i.score ?? 0)) });
  };
  pseudo(RECENT_LABEL, "recent", input.recent);
  if (input.placed) pseudo(PLACED_LABEL, "placed", input.placed);
  if (input.extra) pseudo(input.extra.label, "extra", input.extra.items);

  const byLib = new Map<string, ChooserItem[]>();
  for (const it of input.project ?? []) byLib.set(it.lib, [...(byLib.get(it.lib) ?? []), it]);
  for (const [lib, list] of byLib) {
    const kept = searching ? scoreItems(kind, list, query, input.shownColumns) : [...list];
    if (searching && kept.length === 0) continue;
    kept.sort((a, b) => (searching && a.score !== b.score ? (b.score ?? 0) - (a.score ?? 0) : naturalCompare(a.name, b.name)));
    groups.push({ lib, project: true, pinned: input.pinned.has(lib), items: kept, lazy: false, score: Math.max(0, ...kept.map((i) => i.score ?? 0)) });
  }

  const taken = new Set(groups.map((g) => g.lib));
  const installedByName = new Map(input.installed.map((l) => [l.name, l]));
  if (searching) {
    for (const r of input.results ?? []) {
      if (taken.has(r.name) || r.items.length === 0) continue;
      const lib = installedByName.get(r.name);
      if (lib?.sublibraries?.length) {
        for (const s of subLibraryGroups(lib)) {
          const items = r.items.filter((i) => i.sublib === s.category);
          if (items.length > 0) groups.push({ lib: s.name, description: s.description, pinned: input.pinned.has(s.name), items, lazy: false, score: Math.max(0, ...items.map((i) => i.score ?? 0)), source: lib.name });
        }
        continue;
      }
      groups.push({ lib: r.name, description: r.description, pinned: input.pinned.has(r.name), items: [...r.items], lazy: false, score: r.score });
    }
  } else {
    for (const lib of input.installed) {
      if (taken.has(lib.name)) continue;
      const items = input.loaded.get(lib.name);
      if (lib.sublibraries?.length) {
        for (const s of subLibraryGroups(lib)) {
          const mine = items?.filter((i) => i.sublib === s.category);
          groups.push({ lib: s.name, description: s.description, pinned: input.pinned.has(s.name), items: mine ?? [], count: mine?.length, lazy: !mine, score: 0, source: lib.name });
        }
        continue;
      }
      groups.push({ lib: lib.name, description: lib.description, pinned: input.pinned.has(lib.name), items: items ? [...items] : [], count: items ? items.length : unloadedCount(lib.name, lib.count, input.deletedInFiles ?? input.deleted), lazy: !items, score: 0 });
    }
  }
  return orderGroups(groups, searching);
}

/**
 * What the selection after a search is taken for (`showResults` selects the best match once per answer): the search, how far the answer is, and the marks of
 * deleted names it is listed under. `null` while the marks are not known: nothing is listed then, and the answer is selected from once they are (a key kept
 * from that window would never select it).
 */
export function searchSelectionKey(query: string, results: { indexed: number; libraries: readonly unknown[] }, deleted: ReadonlySet<string> | null): string | null {
  if (deleted === null) return null;
  return `${query}\u0001${results.indexed}\u0001${results.libraries.length}\u0001${[...deleted].sort().join("\u0002")}`;
}

/**
 * The key a footprint selector's answer (`/api/library/fp_select`, which leaves out the footprints Delete marked) is kept under: the symbol's pin count and
 * filters, and the footprint marks it was given under, so a Delete or an undone one is a new ask. `null` marks (not known): a key of their own.
 */
export function footprintSelectionKey(deleted: ReadonlySet<string> | null, pins: number, fpFilters: readonly string[]): string {
  const marks = deleted === null ? "?" : [...deleted].sort().join("\u0002");
  return `${marks}\u0001${pins}\u0001${fpFilters.join(" ")}`;
}

// ------------------------------------------------------------------------------------------------------------------------------------- rows

export type ChooserRow =
  | { kind: "group"; key: string; group: ChooserGroup; open: boolean }
  | { kind: "item"; key: string; group: ChooserGroup; item: ChooserItem; expandable: boolean; open: boolean }
  | { kind: "unit"; key: string; group: ChooserGroup; item: ChooserItem; unit: number };

export const groupKey = (g: { lib: string }) => `g:${g.lib}`;
export const itemKey = (g: { lib: string }, item: { id: string }) => `i:${g.lib}\u0001${item.id}`;
export const unitKey = (g: { lib: string }, item: { id: string }, unit: number) => `u:${g.lib}\u0001${item.id}\u0001${unit}`;

/** Which groups and symbols are open. A search opens every group that has items (and a library with a match, `showResults` expanding the ancestors of the matches). */
export interface OpenState {
  groups: ReadonlySet<string>;
  items: ReadonlySet<string>;
  /** A search is on: every group with items is open. */
  searching: boolean;
}

/** The rows the tree draws, top to bottom: a group row, its item rows when it is open, and under a multi-unit symbol that is open one row per unit. */
export function visibleRows(groups: readonly ChooserGroup[], open: OpenState, kind: ChooserKind = "symbol"): ChooserRow[] {
  const rows: ChooserRow[] = [];
  for (const group of groups) {
    const isOpen = open.groups.has(group.lib) || (open.searching && group.items.length > 0);
    rows.push({ kind: "group", key: groupKey(group), group, open: isOpen });
    if (!isOpen) continue;
    for (const item of group.items) {
      const units = kind === "symbol" ? (item.units ?? 1) : 1;
      const expandable = units > 1;
      const itemOpen = expandable && open.items.has(itemKey(group, item));
      rows.push({ kind: "item", key: itemKey(group, item), group, item, expandable, open: itemOpen });
      if (itemOpen) for (let u = 1; u <= units; u++) rows.push({ kind: "unit", key: unitKey(group, item, u), group, item, unit: u });
    }
  }
  return rows;
}

/** `GetPrevItem` / `GetNextItem`: the key `delta` rows from `from`, kept inside the list; the first row when nothing is selected. */
export function moveSelection(rows: readonly ChooserRow[], from: string | null, delta: number): string | null {
  if (rows.length === 0) return null;
  const at = from === null ? -1 : rows.findIndex((r) => r.key === from);
  if (at < 0) return rows[delta < 0 ? rows.length - 1 : 0]!.key;
  return rows[Math.max(0, Math.min(rows.length - 1, at + delta))]!.key;
}

/** What is chosen when OK is pressed on a row: an item (with the unit a unit row names, 0 for none), nothing for a group. */
export function chosenOf(row: ChooserRow | undefined): { item: ChooserItem; unit: number; group: ChooserGroup } | null {
  if (!row || row.kind === "group") return null;
  return { item: row.item, unit: row.kind === "unit" ? row.unit : 0, group: row.group };
}

/**
 * The row the selection `key` stands for in `rows`, a list just rebuilt: the row of that key; else, for a pick made in a group the rebuild took away (`remembered`,
 * the row it was made on, whose group is no longer one of `groups`), the same item (and unit) where the new list has it under another group; else, while the new
 * list is still on its way (`pending`, [`listPending`]), the row the pick was made on -- a pick the person made does not get lost to a list between two answers
 * (OK stays enabled). Nothing once the list is in and lacks the item. (A group only folded is still one of `groups`: folding moves the selection itself,
 * [`selectionAfterFold`].)
 */
export function pickedRow(rows: readonly ChooserRow[], groups: readonly ChooserGroup[], key: string | null, remembered: ChooserRow | undefined, pending: boolean): ChooserRow | undefined {
  if (key === null) return undefined;
  const exact = rows.find((r) => r.key === key);
  if (exact) return exact;
  if (!remembered || remembered.key !== key || remembered.kind === "group") return undefined;
  if (groups.some((g) => g.lib === remembered.group.lib)) return pending ? remembered : undefined;
  const unit = remembered.kind === "unit" ? remembered.unit : 0;
  const same = rows.find((r) => r.kind === remembered.kind && r.item.id === remembered.item.id && (r.kind === "unit" ? r.unit : 0) === unit);
  if (same) return same;
  return pending ? remembered : undefined;
}

/**
 * Whether the chooser's list is still on its way, so a pick is kept though its row is not in it ([`pickedRow`]): the marks of deleted names not in yet, or a
 * search whose answer is not in, or in only in part (the server still indexing: the final answer decides). A search that failed is not on its way.
 */
export function listPending(o: {
  marksKnown: boolean;
  searching: boolean;
  answer: { status: "ready" | "indexing" } | null;
  /** The search key whose search failed (null: none): a failure of an earlier search does not end this one's wait. */
  failedFor: string | null;
  searchKey: string;
}): boolean {
  if (!o.marksKnown) return true;
  if (!o.searching || o.failedFor === o.searchKey) return false;
  return o.answer === null || o.answer.status === "indexing";
}

/**
 * The selection after the group `lib` is folded: a row inside it (an item or one of its units) gives the selection to the group's row, as KiCad's LIB_TREE
 * on GTK (`wxDataViewCtrl::Collapse`: the cursor leaves the hidden rows for their parent); any other selection stays.
 */
export function selectionAfterFold(key: string | null, lib: string): string | null {
  if (key === null) return key;
  return key.startsWith(`i:${lib}\u0001`) || key.startsWith(`u:${lib}\u0001`) ? groupKey({ lib }) : key;
}

/** The selection after the units of the item row `itemRowKey` are folded: one of them gives the selection to the item's row. */
export function selectionAfterItemFold(key: string | null, itemRowKey: string): string | null {
  if (key === null || !itemRowKey.startsWith("i:")) return key;
  return key.startsWith(`u:${itemRowKey.slice(2)}\u0001`) ? itemRowKey : key;
}

export interface Selection {
  /** Groups to open. */
  open: string[];
  /** The row to select, or null. */
  select: string | null;
}

/**
 * `showResults`: with a query, the best-scoring item is selected (the first of equals in tree order) and its library opened; with none, the preselected
 * item (the most recently used one) in the real library -- not in the recent group -- and else, when there is a single library, its first item.
 */
export function initialSelection(groups: readonly ChooserGroup[], query: string, preselect: string | null): Selection {
  const searching = parseQuery(query).length > 0;
  if (searching) {
    let best: { score: number; key: string } | null = null;
    for (const g of groups)
      for (const item of g.items) {
        const score = item.score ?? 0;
        if (score > 1 && (!best || score > best.score)) best = { score, key: itemKey(g, item) };
      }
    if (best) return { open: [], select: best.key };
    const first = groups.find((g) => g.items.length > 0);
    return { open: [], select: first ? itemKey(first, first.items[0]!) : null };
  }
  if (preselect) {
    for (const g of groups) {
      if (g.pseudo) continue;
      const item = g.items.find((i) => i.id === preselect);
      if (item) return { open: [g.lib], select: itemKey(g, item) };
    }
    const recent = groups.find((g) => g.pseudo === "recent");
    const item = recent?.items.find((i) => i.id === preselect);
    if (recent && item) return { open: [recent.lib], select: itemKey(recent, item) };
  }
  const libs = groups.filter((g) => !g.pseudo);
  if (libs.length === 1 && libs[0]!.items.length > 0) return { open: [libs[0]!.lib], select: itemKey(libs[0]!, libs[0]!.items[0]!) };
  return { open: [], select: null };
}

/** The key of the row for item `id` in the first real library that holds it (what Preselect finds), or null. */
export function keyOfItem(groups: readonly ChooserGroup[], id: string): string | null {
  for (const g of groups) {
    if (g.pseudo) continue;
    const item = g.items.find((i) => i.id === id);
    if (item) return itemKey(g, item);
  }
  return null;
}

// --------------------------------------------------------------------------------------------------------------------------------- footprints

/** `PANEL_SYMBOL_CHOOSER::populateFootprintSelector`'s `FilterByFootprintFilters`: the symbol's `ki_fp_filters` (space separated) as lower-case patterns. */
export function footprintFilterPatterns(filters: readonly string[] | string | undefined): string[] {
  const list = typeof filters === "string" ? filters.split(/\s+/) : [...(filters ?? [])];
  return list.map((f) => f.trim().toLowerCase()).filter((f) => f !== "");
}

/** `FOOTPRINT_CHOOSER_FRAME::filterFootprint`: a pattern with a colon is matched against `lib:name`, any other against the name; any one match passes. */
export function passesFootprintFilters(patterns: readonly string[], lib: string, name: string): boolean {
  if (patterns.length === 0) return true;
  const bare = name.toLowerCase();
  const qualified = `${lib.toLowerCase()}:${bare}`;
  return patterns.some((p) => wildcardFull(p, p.includes(":") ? qualified : bare));
}

/** `GetFootprintDocumentationURL`: a link in the description, without the punctuation or the parenthesis that ends it; null when there is none. */
export function urlIn(description: string): string | null {
  const at = description.search(/https?:/);
  if (at < 0) return null;
  let url = "";
  let nesting = 0;
  for (const ch of description.slice(at)) {
    const code = ch.codePointAt(0) ?? 0;
    if (code <= 0x20 || code >= 0x7f || ch === '"') break;
    if (ch === "(") nesting++;
    else if (ch === ")" && --nesting < 0) break;
    url += ch;
  }
  url = url.replace(/[.,:;]+$/, "");
  return url === "" ? null : url;
}
