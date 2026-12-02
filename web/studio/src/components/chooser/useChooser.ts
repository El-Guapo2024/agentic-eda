// The state of one chooser dialog (`LIB_TREE` + its `LIB_TREE_MODEL_ADAPTER`): the search text, what it finds, which libraries are open, what is selected.
// Shared by the Symbol Chooser and the Footprint Chooser; the rules are kicad-port/libChooser.ts's, the data comes from api/libraryChooserClient.ts.
//
//   - The search runs 200 ms after the last key (`LIB_TREE::onQueryText`'s debounce timer). The installed libraries are searched on the server, which reads
//     them lazily: while it has not finished the answer says so and is asked again (`indexing`), the matches growing as libraries are read.
//   - A library's items are fetched when it is opened, once, as names and descriptions: a collapsed library costs nothing.
//   - After a search the best match is selected and its library open (`showResults`); with no search, the item last used.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { fetchDeletedMarks, fetchEntries, searchInstalled, warmUpSearch, type ChooserFilter, type DeletedMarks, type SearchAnswer } from "../../api/libraryChooserClient";
import { askInstalledLibraries, installedGeneration, LIBRARIES_RETRY_FIRST_MS, LIBRARIES_RETRY_MS, type InstalledLibrary } from "../../api/libraryIndexClient";
import { useLibrariesGeneration } from "../../state/liveLibraries";
import {
  composeGroups,
  initialSelection,
  keyOfItem,
  moveSelection,
  parseQuery,
  listPending,
  pickedRow,
  searchSelectionKey,
  selectionAfterFold,
  selectionAfterItemFold,
  sourceLibrary,
  splitId,
  visibleRows,
  type ChooserGroup,
  type ChooserItem,
  type ChooserKind,
  type ChooserRow,
} from "../../kicad-port/libChooser";
import { useLibraryTree } from "../../state/libraryTree";
import { useLibTreeColumns } from "../../state/libTreeColumns";

export interface ChooserOptions {
  kind: ChooserKind;
  /** The dialog is open: nothing is fetched while it is not. */
  active: boolean;
  recent: readonly ChooserItem[];
  placed?: readonly ChooserItem[];
  project?: readonly ChooserItem[];
  extra?: { label: string; items: readonly ChooserItem[] };
  /** What the server narrows the installed libraries by. */
  filter?: ChooserFilter;
  /** The same narrowing for the items the browser holds (recent, placed, project, extra). */
  keep?: (item: ChooserItem) => boolean;
  /** The item to open on (`Lib:Name`): the one last used, or the symbol's current footprint. */
  preselect: string | null;
  /** The name the tree keeps its open libraries under (`LIB_TREE`'s `m_LibTree` settings key: "symbols", or "power" for Place Power's); the kind by default. */
  treeKey?: string;
}

export interface SearchStatus {
  /** There is a search text. */
  searching: boolean;
  /** The server is still reading libraries for it, or has not answered it yet. */
  indexing: boolean;
  /** The search text the list answers in full (`""` with no search), or `null` while the answer to the one typed is still to come. */
  answered: string | null;
  indexed: number;
  total: number;
  matches: number;
  truncated: boolean;
  error: string | null;
}

export interface Chooser {
  query: string;
  setQuery: (q: string) => void;
  groups: ChooserGroup[];
  rows: ChooserRow[];
  selectedKey: string | null;
  selectedRow: ChooserRow | undefined;
  select: (key: string | null) => void;
  /** Arrow keys: the selection moves; this counts as the person choosing, so the next search result does not take the selection back. */
  move: (delta: number) => void;
  toggleGroup: (lib: string) => void;
  toggleItem: (key: string) => void;
  openGroup: (lib: string, open: boolean) => void;
  status: SearchStatus;
  loading: ReadonlySet<string>;
  /** How many installed libraries there are (0 where KiCad is not installed). */
  libraries: number;
}

const DEBOUNCE_MS = 200;
/** While the chooser is up, how often the marks of deleted names are asked again. */
const MARKS_POLL_MS = 2000;
/** After this many failed asks the chooser lists what the libraries hold (it keeps asking). */
const MARKS_FAILURES_OPEN = 3;
/** A marks request not answered in this long is abandoned and counts as a failure. */
const MARKS_TIMEOUT_MS = 4000;
const NO_MARKS: DeletedMarks = { deleted: new Set(), inFiles: new Set() };
const sameSet = (a: ReadonlySet<string>, b: ReadonlySet<string>) => a.size === b.size && [...a].every((x) => b.has(x));

/** The libraries that were open when a chooser was last closed (`m_LibTree.open_libs`), per tree (`treeKey`), for this page's life. */
const rememberedOpen = new Map<string, Set<string>>();

/** How often the power chooser asks again which libraries hold a power symbol while the server is still reading them. */
const POWER_LIBS_POLL_MS = 500;

export function useChooser(o: ChooserOptions): Chooser {
  const { kind, active } = o;
  const pinned = useLibraryTree(kind).pinned;
  // the page's library answers were dropped (a table or a library changed on disk, state/liveLibraries.ts): the open chooser asks again in place
  const generation = useLibrariesGeneration();
  const generationRef = useRef(generation);
  generationRef.current = generation;
  const [query, setQueryState] = useState("");
  const [debounced, setDebounced] = useState("");
  const [installed, setInstalled] = useState<InstalledLibrary[]>([]);
  const [loaded, setLoaded] = useState<ReadonlyMap<string, readonly ChooserItem[]>>(new Map());
  const [loading, setLoading] = useState<ReadonlySet<string>>(new Set());
  // The server's answer, with the search it answers (kind, words, filter): an answer is shown only under the search it was asked for. While the answer to a new
  // search is on its way the chooser says "Searching…" and lists what the browser holds, never the last search's matches under the new words (they read as
  // matches of the new search: a stale `resistance<10k` list under `resistance>10k`, lib-choosers' flake of 2026-11-06).
  const [answer, setAnswer] = useState<{ for: string; answer: SearchAnswer } | null>(null);
  // A failed search, with the key of the search it belongs to: only a failure of the search on screen ends its wait (`listPending`) or is shown; it is
  // forgotten when the box empties and when a search starts, so the same text typed again waits for its own answer.
  const [failure, setFailure] = useState<{ for: string; message: string } | null>(null);
  // a library's items that did not load (the browsing tree), with the library: shown while browsing, never as a search's error; that library's items
  // loading later (opened again, the box emptied) takes it away
  const [loadError, setLoadError] = useState<{ lib: string; message: string } | null>(null);
  const [openGroups, setOpenGroups] = useState<ReadonlySet<string>>(new Set());
  const [openItems, setOpenItems] = useState<ReadonlySet<string>>(new Set());
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const moved = useRef(false);

  const filterKey = JSON.stringify(o.filter ?? {});
  const searching = parseQuery(debounced).length > 0;
  // the tree's shown columns: their fields are search words (`RebuildSearchTerms`), so a change of columns is a new search
  const shownColumns = useLibTreeColumns(kind === "symbol" ? "symbol_chooser" : "footprint_chooser");
  const wordsKey = `${kind}\u0001${debounced}\u0001${filterKey}`;
  const searchKey = `${wordsKey}\u0001${shownColumns.join("\t")}`;
  const results = answer && answer.for === searchKey ? answer.answer : null;
  // What the tree lists: the answer to this search, or, while the columns alone changed (Select Columns...), the answer to the same words under the columns
  // before -- KiCad's `RebuildSearchTerms` re-scores the tree in place and never empties it, so the matches stay listed until the new columns' answer is in
  // (`answered` still says the answer is to come). Never another search's words (the stale-list flake above).
  const listed = results ?? (answer && answer.for.slice(0, answer.for.lastIndexOf("\u0001")) === wordsKey ? answer.answer : null);
  const treeKey = o.treeKey ?? kind;
  const onlyPower = !!o.filter?.onlyPower;
  /** With the power filter: the installed libraries that hold a power symbol, as far as the server has read them (null until it answers). */
  const [powerLibs, setPowerLibs] = useState<ReadonlySet<string> | null>(null);

  // Open: start from a clean slate, ask for the library names and start the server reading them.
  const preselect = o.preselect;
  useEffect(() => {
    if (!active) return;
    setQueryState("");
    setDebounced("");
    setAnswer(null);
    setFailure(null);
    setLoadError(null);
    setOpenItems(new Set());
    setSelectedKey(null);
    moved.current = false;
    const start = new Set(rememberedOpen.get(treeKey) ?? []);
    if (preselect) start.add(splitId(preselect).lib);
    setOpenGroups(start);
    let cancelled = false;
    // a busy server is asked again; until it answers the list is empty (not another kind's). A change of the tables ends this ask: the ask below takes over
    // (an answer of the old tables, or a late failure, must not replace its list)
    const g = installedGeneration();
    askInstalledLibraries(kind, () => !cancelled && g === installedGeneration(), setInstalled, () => setInstalled((p) => (p.length ? [] : p)));
    warmUpSearch(kind);
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, kind]);

  // What Delete and Rename took out of a library (its file holds it until the library's Save): the chooser lists it nowhere, as the library trees do not
  // (`withoutDeleted`). KiCad deletes a footprint's file at once and a symbol's buffer, so its chooser never sees one. Nothing is listed or preselected until the
  // marks are in (a deleted recent item would be selected and previewed, and Enter would send a refused place); a failed ask is made again, and after a few
  // failures the chooser lists what the libraries hold meanwhile. While the chooser is up the marks are asked again now and then, and when the libraries
  // change: another tab, an agent, an undo or a Save elsewhere can change them.
  const [marks, setMarks] = useState<DeletedMarks | null>(null);
  useEffect(() => {
    if (!active) {
      setMarks(null);
      return;
    }
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let inFlight: AbortController | undefined;
    const ask = (failures: number) => {
      // a request that hangs counts as a failed one
      const ctl = new AbortController();
      const hang = setTimeout(() => ctl.abort(), MARKS_TIMEOUT_MS);
      inFlight = ctl;
      fetchDeletedMarks(kind, ctl.signal).finally(() => clearTimeout(hang)).then(
        (m) => {
          if (cancelled) return;
          setMarks((prev) => (prev && sameSet(prev.deleted, m.deleted) && sameSet(prev.inFiles, m.inFiles) ? prev : m));
          timer = setTimeout(() => ask(0), MARKS_POLL_MS);
        },
        () => {
          if (cancelled) return;
          if (failures + 1 >= MARKS_FAILURES_OPEN) setMarks((prev) => prev ?? NO_MARKS);
          timer = setTimeout(() => ask(failures + 1), failures === 0 ? LIBRARIES_RETRY_FIRST_MS : LIBRARIES_RETRY_MS);
        }
      );
    };
    ask(0);
    return () => {
      cancelled = true;
      clearTimeout(timer);
      inFlight?.abort();
    };
  }, [active, kind, generation]);
  // a later answer that marks the selected item: it is no longer selected
  useEffect(() => {
    if (!marks || !selectedKey) return;
    const id = selectedKey.split("\u0001")[1];
    if (id && marks.deleted.has(id)) setSelectedKey(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [marks]);

  // Closing: the libraries that were open are open the next time (`m_LibTree.open_libs`).
  const openRef = useRef(openGroups);
  openRef.current = openGroups;
  useEffect(
    () => () => {
      rememberedOpen.set(treeKey, new Set([...openRef.current].filter((l) => !l.startsWith("--"))));
    },
    [treeKey]
  );

  // The power chooser's tree shows the libraries with a power symbol (`LIB_TREE_MODEL_ADAPTER` hides a library whose items the power filter all hides):
  // the server names them as it reads the libraries, so it is asked again until it has read them all.
  useEffect(() => {
    if (!active || !onlyPower) {
      setPowerLibs(null);
      return;
    }
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const ask = async () => {
      try {
        const answer = await searchInstalled(kind, "", o.filter);
        if (cancelled) return;
        setPowerLibs(new Set(answer.powerLibraries ?? []));
        if (answer.status === "indexing") timer = setTimeout(() => void ask(), POWER_LIBS_POLL_MS);
      } catch {
        if (!cancelled) setPowerLibs(new Set());
      }
    };
    void ask();
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, kind, onlyPower, generation]);
  const shownInstalled = useMemo(() => (onlyPower ? installed.filter((l) => powerLibs?.has(l.name)) : installed), [installed, onlyPower, powerLibs]);

  // The search text, after the debounce.
  const setQuery = useCallback((q: string) => {
    setQueryState(q);
    moved.current = false;
  }, []);
  useEffect(() => {
    if (!active) return;
    const t = setTimeout(() => setDebounced(query), query === "" ? 0 : DEBOUNCE_MS);
    return () => clearTimeout(t);
  }, [active, query]);

  // The search itself: the server's answer, asked again while it is still indexing.
  useEffect(() => {
    if (!active) return;
    if (!searching) {
      setAnswer(null);
      setFailure(null);
      return;
    }
    const key = searchKey;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const ctl = new AbortController();
    // a new search (or the same text asked again, the libraries having changed): the failure an earlier ask left is not this one's
    setFailure(null);
    const run = async () => {
      try {
        const got = await searchInstalled(kind, debounced, o.filter, ctl.signal, shownColumns);
        if (cancelled) return;
        setAnswer({ for: key, answer: got });
        if (got.status === "indexing") timer = setTimeout(() => void run(), 500);
      } catch (e) {
        if (cancelled || (e instanceof DOMException && e.name === "AbortError")) return;
        setFailure({ for: key, message: e instanceof Error ? e.message : String(e) });
      }
    };
    void run();
    return () => {
      cancelled = true;
      clearTimeout(timer);
      ctl.abort();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, kind, debounced, searching, filterKey, searchKey, generation]);

  // A narrower filter changes what a library holds: forget what was loaded.
  useEffect(() => {
    setLoaded(new Map());
    setLoading(new Set());
    setLoadError(null); // every library is asked again
  }, [filterKey, kind]);

  // The libraries changed on disk (PARITY-common.md section 34): the list of libraries and the items of the open ones are asked again, the search and
  // the selection kept.
  useEffect(() => {
    if (generation === 0) return;
    setLoaded(new Map());
    setLoading(new Set());
    setLoadError(null); // the libraries are asked again
    if (!active) return;
    let cancelled = false;
    // a busy server is asked again: the list of the old tables would miss a library just added
    const g = installedGeneration();
    askInstalledLibraries(kind, () => !cancelled && g === installedGeneration(), setInstalled);
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [generation]);

  // An open installed library gets its items.
  const installedNames = useMemo(() => new Set(installed.map((l) => l.name)), [installed]);
  useEffect(() => {
    if (!active || searching) return;
    // a sub-library's group ("Nickname - Category") loads its library (UI-LEFT-3 L3-3)
    for (const lib of new Set([...openGroups].map((g) => sourceLibrary(installed, g)))) {
      if (!installedNames.has(lib) || loaded.has(lib) || loading.has(lib)) continue;
      setLoading((prev) => new Set(prev).add(lib));
      const asked = generationRef.current;
      fetchEntries(kind, lib, o.filter)
        // an answer asked before the libraries changed is not the library's now
        .then((items) => {
          if (asked !== generationRef.current) return;
          setLoaded((prev) => new Map(prev).set(lib, items));
          setLoadError((prev) => (prev !== null && prev.lib === lib ? null : prev));
        })
        .catch((e) => asked === generationRef.current && setLoadError({ lib, message: e instanceof Error ? e.message : String(e) }))
        .finally(() =>
          setLoading((prev) => {
            const next = new Set(prev);
            next.delete(lib);
            return next;
          })
        );
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, searching, openGroups, installedNames, loaded, filterKey]);

  const keep = o.keep;
  const kept = useCallback((items: readonly ChooserItem[] | undefined) => (items ? (keep ? items.filter(keep) : [...items]) : undefined), [keep]);
  const groups = useMemo(
    () =>
      marks === null
        ? []
        : composeGroups({
        kind,
        query: searching ? debounced : "",
        recent: kept(o.recent) ?? [],
        placed: kept(o.placed),
        project: kept(o.project),
        extra: o.extra ? { label: o.extra.label, items: kept(o.extra.items) ?? [] } : undefined,
        installed: shownInstalled,
        loaded,
        results: listed ? listed.libraries : null,
        pinned,
        shownColumns,
        deleted: marks.deleted,
        deletedInFiles: marks.inFiles,
      }),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [kind, searching, debounced, o.recent, o.placed, o.project, o.extra, shownInstalled, loaded, listed, pinned, kept, shownColumns, marks]
  );
  const rows = useMemo(() => visibleRows(groups, { groups: openGroups, items: openItems, searching }, kind), [groups, openGroups, openItems, searching, kind]);

  // What is selected when the list changes under a new search: the best match (`showResults`), unless the person has moved since typing.
  const seen = useRef("");
  useEffect(() => {
    if (!active) return;
    if (searching) {
      if (results === null || moved.current) return;
      // (nothing is listed until the marks are in: the answer is selected from once they are)
      const sig = searchSelectionKey(debounced, results, marks?.deleted ?? null);
      if (sig === null || sig === seen.current) return;
      seen.current = sig;
      setSelectedKey(initialSelection(groups, debounced, null).select);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, searching, results, debounced, groups, marks]);

  // Back to no search: the item last used, in its library, once that is loaded.
  const preselected = useRef<string | null>(null);
  useEffect(() => {
    if (!active) {
      preselected.current = null;
      return;
    }
    if (searching || !preselect || preselected.current === preselect) return;
    const sel = initialSelection(groups, "", preselect);
    if (sel.select) {
      preselected.current = preselect;
      setSelectedKey(sel.select);
      if (sel.open.length > 0) setOpenGroups((prev) => new Set([...prev, ...sel.open]));
    } else if (keyOfItem(groups, preselect)) {
      preselected.current = preselect;
      setSelectedKey(keyOfItem(groups, preselect));
    }
  }, [active, searching, preselect, groups]);

  // Nothing preselected and a single library: its first item.
  useEffect(() => {
    if (!active || searching || preselect || selectedKey !== null || moved.current) return;
    const sel = initialSelection(groups, "", null);
    if (sel.select) {
      setSelectedKey(sel.select);
      if (sel.open.length > 0) setOpenGroups((prev) => new Set([...prev, ...sel.open]));
    }
  }, [active, searching, preselect, selectedKey, groups]);

  const select = useCallback((key: string | null) => {
    moved.current = true;
    setSelectedKey(key);
  }, []);
  const move = useCallback(
    (delta: number) => {
      moved.current = true;
      setSelectedKey((cur) => moveSelection(rows, cur, delta));
    },
    [rows]
  );
  const openGroup = useCallback((lib: string, open: boolean) => {
    setOpenGroups((prev) => {
      const next = new Set(prev);
      if (open) next.add(lib);
      else next.delete(lib);
      return next;
    });
    if (!open) setSelectedKey((cur) => selectionAfterFold(cur, lib));
  }, []);
  const toggleGroup = useCallback(
    (lib: string) => {
      const row = rows.find((r) => r.kind === "group" && r.group.lib === lib);
      openGroup(lib, !(row && row.kind === "group" && row.open));
    },
    [rows, openGroup]
  );
  const toggleItem = useCallback(
    (key: string) => {
      const folding = openItems.has(key);
      setOpenItems((prev) => {
        const next = new Set(prev);
        if (next.has(key)) next.delete(key);
        else next.add(key);
        return next;
      });
      if (folding) setSelectedKey((cur) => selectionAfterItemFold(cur, key));
    },
    [openItems]
  );

  // A pick survives the list's rebuilds (the marks arriving, a search's answer still on its way, the answer itself): `pickedRow`. The search text set as the
  // chooser opens takes the tree to the browser's groups alone for a moment after the debounce, so a row picked in the tree just before was not there, and
  // OK was disabled until the answer came.
  const remembered = useRef<ChooserRow | undefined>(undefined);
  const pending = listPending({ marksKnown: marks !== null, searching, answer: listed, failedFor: failure?.for ?? null, searchKey });
  const selectedRow = pickedRow(rows, groups, selectedKey, remembered.current, pending);
  useEffect(() => {
    if (!selectedRow) {
      if (!pending) remembered.current = undefined;
      return;
    }
    remembered.current = selectedRow;
    // the same item found under another group: the selection follows it there (the arrow keys move from it)
    if (selectedRow.key !== selectedKey && rows.includes(selectedRow)) setSelectedKey(selectedRow.key);
  }, [selectedRow, selectedKey, rows, pending]);
  return {
    query,
    setQuery,
    groups,
    rows,
    selectedKey,
    selectedRow,
    select,
    move,
    toggleGroup,
    toggleItem,
    openGroup,
    status: {
      searching,
      indexing: searching && (results === null || results.status === "indexing"),
      answered: !searching ? "" : results !== null && results.status !== "indexing" ? debounced : null,
      indexed: results?.indexed ?? 0,
      total: results?.total ?? 0,
      matches: results?.matches ?? 0,
      truncated: results?.truncated ?? false,
      error: searching ? (failure !== null && failure.for === searchKey ? failure.message : null) : (loadError?.message ?? null),
    },
    loading,
    libraries: shownInstalled.length,
  };
}

/**
 * A modal chooser keeps the keyboard: a click on something that is not a field or a button (a row of the tree, the preview) does not take the focus from the
 * search box, so typing goes on there, and a key pressed anywhere inside never reaches the board's hotkeys (`M`, `R`, ... must not move a part behind the
 * dialog). The tree's own keys (arrows, Enter, Escape) are the dialogs' `onKeyDown`.
 */
export const chooserFocusGuard = {
  onMouseDown: (e: React.MouseEvent) => {
    if (!(e.target as HTMLElement).closest("input, textarea, select, a, button")) e.preventDefault();
  },
};
