// The name list behind a library tree: every footprint / symbol the editor can open, and which of them are entries of the
// project library itself -- polled like the editors poll their open document; `notifyLibraryChanged()` (called by the library
// actions after a verb) refreshes every mounted list at once instead of waiting for the next tick -- plus KiCad's INSTALLED libraries:
// the library names the moment the tree mounts, one library's item names when it is opened (`load`), every library's names only when the
// search box needs them (`ensureSearchIndex`). Everything installed is read from the server once and kept (api/libraryIndexClient.ts).
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { SymbolEditorNames } from "../../api/types";
import { fetchFootprintLibraryNames, fetchSymbolEditorNames } from "../../api/client";
import { fetchModified } from "../../api/librarySaveClient";
import { fetchAllInstalledItems, fetchInstalledItems, fetchInstalledLibraries, knownInstalledItems, knownInstalledLibraries, knownSearchIndex, onInstalledItemsUpdated, onInstalledLibrariesReset, type LibraryKind } from "../../api/libraryIndexClient";
import type { InstalledLib, TreeItem } from "../../kicad-port/libraryTreeModel";

const listeners = new Set<() => void>();
const NO_DERIVED: Readonly<Record<string, string>> = {};
const NONE_MODIFIED: ReadonlySet<string> = new Set();

/** Tell every mounted library tree to re-read its names now. */
export function notifyLibraryChanged(): void {
  for (const l of [...listeners]) l();
}

export type { LibraryKind };

export interface LibraryNames {
  /** What the editor already lists: the project's entries, what the board's model resolves, the built-in table. */
  items: TreeItem[];
  /** The derived symbols of the project library, each with its parent (`(extends ...)`); empty for the footprint tree. */
  derived: Readonly<Record<string, string>>;
  /** The items (`Lib:Name`) and the libraries whose design copy is not what the library's file holds: the tree marks them " *" (`IsSymbolModified`). */
  modified: ReadonlySet<string>;
  refresh: () => Promise<void>;
  /** KiCad's installed libraries (names, counts where cheap). */
  installed: InstalledLib[];
  /** The item names of every installed library loaded so far, by library (bare names). */
  loaded: ReadonlyMap<string, readonly string[]>;
  /** Libraries whose items are being fetched right now. */
  loading: ReadonlySet<string>;
  /** Load one installed library's items (no-op when loaded or on its way). */
  load: (lib: string) => void;
  /** The search box needs every library's names: "loading" while the server builds them. */
  searchIndex: "idle" | "loading" | "ready";
  /** The search box's text changed (`query`; none: the text it last gave): every library's names are asked for while it has text. */
  ensureSearchIndex: (query?: string) => void;
}

export function useLibraryNames(kind: LibraryKind): LibraryNames {
  const [items, setItems] = useState<TreeItem[]>([]);
  const [derived, setDerived] = useState<Readonly<Record<string, string>>>(NO_DERIVED);
  const [modified, setModified] = useState<ReadonlySet<string>>(NONE_MODIFIED);
  const [deleted, setDeleted] = useState<ReadonlySet<string>>(NONE_MODIFIED);
  const [installed, setInstalled] = useState<InstalledLib[]>(() => knownInstalledLibraries(kind) ?? []);
  const [loaded, setLoaded] = useState<ReadonlyMap<string, readonly string[]>>(() => knownInstalledItems(kind));
  const [loading, setLoading] = useState<ReadonlySet<string>>(new Set());
  const [searchIndex, setSearchIndex] = useState<"idle" | "loading" | "ready">(() => (knownSearchIndex(kind) ? "ready" : "idle"));
  // Read through refs by the stable callbacks below (an effect in the tree calls `load` on every render that opens a group).
  const loadedRef = useRef(loaded);
  loadedRef.current = loaded;
  const loadingRef = useRef(new Set<string>());
  const searchStarted = useRef(searchIndex !== "idle");
  // (the reset listener below restarts a search under way: it is registered before `ensureSearchIndex` is made)
  const ensureSearchIndexRef = useRef<(query?: string) => void>(() => {});
  // the search box's text (the tree gives it on every change), and the tables' generation the answers in hand belong to: a handler of an ask made before a
  // reset does nothing
  const query = useRef("");
  const generation = useRef(0);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const refresh = useCallback(async () => {
    try {
      const r = kind === "footprint" ? await fetchFootprintLibraryNames() : await fetchSymbolEditorNames();
      const project = new Set(r.project ?? []);
      setItems(r.names.map((name) => ({ name, project: project.has(name) })));
      // what Delete and Rename took out of a library: not listed, though the file still holds it until the library is saved (KiCad lists the buffer)
      const gone = r.deleted ?? [];
      setDeleted((prev) => (prev.size === gone.length && gone.every((n) => prev.has(n)) ? prev : new Set(gone)));
      const d: Readonly<Record<string, string>> | undefined = kind === "symbol" ? (r as SymbolEditorNames).derived : undefined;
      // keep the same object while nothing changed, so the tree menu is not rebuilt on every poll
      setDerived((prev) => (JSON.stringify(prev) === JSON.stringify(d ?? NO_DERIVED) ? prev : d ?? NO_DERIVED));
    } catch {
      /* the backend is busy or restarting: keep the list we have */
    }
    try {
      const m = await fetchModified(kind);
      const next = [...m.items, ...m.libraries].sort();
      setModified((prev) => (prev.size === next.length && next.every((n) => prev.has(n)) ? prev : new Set(next)));
    } catch {
      /* keep the marks we have */
    }
  }, [kind]);

  useEffect(() => {
    void refresh();
    const id = setInterval(() => void refresh(), 1500);
    const l = () => void refresh();
    listeners.add(l);
    return () => {
      clearInterval(id);
      listeners.delete(l);
    };
  }, [refresh]);

  // The installed libraries' names: one cheap request, kept for the page's lifetime.
  useEffect(() => {
    let cancelled = false;
    const g = generation.current;
    // (no KiCad install answers an empty list; a busy server is asked again)
    askLibraries(kind, () => !cancelled && g === generation.current, setInstalled);
    return () => {
      cancelled = true;
    };
  }, [kind]);

  // The library tables changed (Manage Libraries, New Library, Configure Paths): what was listed is stale, so ask the server again.
  useEffect(
    () =>
      onInstalledLibrariesReset(() => {
        // a search under way (the box has text) searches the new tables at once -- KiCad's SyncLibraryTree keeps the filter applied; left idle, the tree
        // showed nothing until the text changed. An empty box asks for nothing (every library's names are large).
        generation.current += 1;
        searchStarted.current = false;
        loadingRef.current.clear();
        setLoading(new Set());
        setLoaded(new Map());
        setSearchIndex("idle");
        if (query.current) ensureSearchIndexRef.current();
        const g = generation.current;
        // a busy server is asked again: the list kept until then is of the old tables (a library just made was missing until the next change)
        askLibraries(kind, () => alive.current && g === generation.current, setInstalled);
      }),
    [kind]
  );

  // A library's names changed once KiCad's parser's verdict on it landed (a file it refuses leaves the tree): the shown list follows.
  useEffect(
    () =>
      onInstalledItemsUpdated((k, lib, names) => {
        if (k !== kind || !alive.current) return;
        setLoaded((prev) => (prev.has(lib) ? new Map(prev).set(lib, names) : prev));
      }),
    [kind]
  );

  const load = useCallback(
    (lib: string) => {
      if (loadedRef.current.has(lib) || loadingRef.current.has(lib)) return;
      loadingRef.current.add(lib);
      setLoading(new Set(loadingRef.current));
      const g = generation.current;
      fetchInstalledItems(kind, lib)
        .then((names) => {
          if (alive.current && g === generation.current) setLoaded((prev) => new Map(prev).set(lib, names));
        })
        .catch(() => {
          /* the library vanished or the server is busy: the group stays empty and can be opened again */
        })
        .finally(() => {
          if (g !== generation.current) return; // the reset cleared what was loading
          loadingRef.current.delete(lib);
          if (alive.current) setLoading(new Set(loadingRef.current));
        });
    },
    [kind]
  );
  const ensureSearchIndex = useCallback((text?: string) => {
    if (text !== undefined) query.current = text;
    if (!query.current || searchStarted.current) return;
    searchStarted.current = true;
    setSearchIndex("loading");
    const g = generation.current;
    fetchAllInstalledItems(kind)
      .then((all) => {
        if (!alive.current || g !== generation.current) return;
        setLoaded((prev) => new Map([...prev, ...Object.entries(all)]));
        setSearchIndex("ready");
      })
      .catch(() => {
        if (g !== generation.current) return;
        searchStarted.current = false;
        if (alive.current) setSearchIndex("idle");
      });
  }, [kind]);
  ensureSearchIndexRef.current = ensureSearchIndex;

  // the installed items less what Delete and Rename took out of their library (`deleted`)
  const shown = useMemo(() => withoutDeleted(loaded, deleted), [loaded, deleted]);
  return { items, derived, modified, refresh, installed, loaded: shown, loading, load, searchIndex, ensureSearchIndex };
}

/** How often, and how many times, an installed-library list the server did not give is asked again. */
const LIBRARIES_RETRY_MS = 1500;
const LIBRARIES_RETRIES = 20;

/** The installed libraries' names, given to `take` while `wanted()` holds; a failed ask is made again (`LIBRARIES_RETRY_MS`, at most `LIBRARIES_RETRIES` times). */
function askLibraries(kind: LibraryKind, wanted: () => boolean, take: (libs: InstalledLib[]) => void, tries = 0): void {
  fetchInstalledLibraries(kind)
    .then((libs) => {
      if (wanted()) take(libs);
    })
    .catch(() => {
      if (wanted() && tries < LIBRARIES_RETRIES) setTimeout(() => askLibraries(kind, wanted, take, tries + 1), LIBRARIES_RETRY_MS);
    });
}

/** The item names of each library less the ones `deleted` names (`Lib:Name`); the same map when nothing is deleted. */
export function withoutDeleted(loaded: ReadonlyMap<string, readonly string[]>, deleted: ReadonlySet<string>): ReadonlyMap<string, readonly string[]> {
  if (deleted.size === 0) return loaded;
  const out = new Map<string, readonly string[]>();
  for (const [lib, names] of loaded) out.set(lib, names.some((n) => deleted.has(`${lib}:${n}`)) ? names.filter((n) => !deleted.has(`${lib}:${n}`)) : names);
  return out;
}
