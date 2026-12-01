// Aperture pads check (docs/parity/findings/dog-board-todo.md, task-aperture-pads): a board whose parts are on library footprints with pads on no copper layer
// (`Package_TO_SOT_SMD:TDSON-8-1`'s eight paste windows and drain mask opening, `Package_SO:HTSSOP-28-1EP_..`'s and `Package_SON:WSON-12-1EP_..`'s paste windows,
// all numbered "") loads and draws, and those pads are not among the studio's pads: they have no copper and no net (`PAD::IsAperturePad`, `CN_LIST::Add( PAD* )`),
// so they are in no pad list, take no part in the ratsnest and show as no unconnected pad. The board file the studio writes has them (the Rust tests hold that).
// Then Ctrl+E and Update Footprint on Board with nothing edited (task-aperture-pads-2): the Footprint Editor's copy has the pads on no copper and the library pads' own
// margins (`LoadFootprintFromBoard` clones every pad), its .kicad_mod has them, and the board has them after the save (a second Ctrl+E shows them again); the save
// renames no net (task-aperture-pads-3: a footprint's record made by the save no longer passes the board off as one read from a KiCad file).
// Runs on a served board with such a part (tools/run-all-checks.sh makes one from web/studio/e2e/aperture-pads-board.yaml; a copy of a real board works too).
// run-all-checks: board=aperture-pads
// `PLAYWRIGHT_MODULE=... node web/studio/e2e/run-check.mjs http://localhost:N/ web/studio/e2e/aperture-pads.check.js`.
// It answers through `window.__aperturePadsCheck`: { results: [{ name, ok, notes }], done, ok, wait(ms) }.
(async () => {
  const results = [];
  const check = (window.__aperturePadsCheck = { results, done: false, ok: false, wait: null });
  const sleep = async (ms) => { const t0 = Date.now(); while (Date.now() - t0 < ms) await fetch("/api/version").then((r) => r.text()); };
  check.wait = async (ms = 120000) => { const t0 = Date.now(); while (!check.done && Date.now() - t0 < ms) await fetch("/index.html").then((r) => r.text()); return { done: check.done, ok: check.ok, n: results.length, failed: results.filter((r) => !r.ok).map((r) => r.name), results }; };
  const until = async (fn, ms = 30000) => { const t0 = Date.now(); let v; while (!(v = await fn()) && Date.now() - t0 < ms) await sleep(100); return v; };
  const step = (name) => { const r = { name, ok: true, notes: [] }; results.push(r); return { ok: (m) => r.notes.push(`ok: ${m}`), fail: (m) => { r.ok = false; r.notes.push(`FAIL: ${m}`); } }; };
  try {
    // the copper pads of each footprint with aperture pads (the library's numbered pads)
    const copper = { "Package_TO_SOT_SMD:TDSON-8-1": 5, "Package_SON:WSON-12-1EP_3x3mm_P0.5mm_EP1.5x2.5mm": 13 };
    const loads = step("the board loads and draws");
    const canvas = await until(() => document.querySelector(".pcb-canvas-container canvas"), 60000);
    canvas ? loads.ok("the board canvas is up") : loads.fail("no board canvas");
    const st = await fetch("/api/state", { cache: "no-store" }).then((r) => r.json());
    const parts = st.parts.filter((p) => p.placed && /TDSON-8-1|HTSSOP-28-1EP|WSON-12-1EP/.test(p.footprint ?? ""));
    parts.length ? loads.ok(`${parts.length} parts on footprints with aperture pads: ${parts.map((p) => p.ref).join(" ")}`) : loads.fail("no part on a footprint with aperture pads");

    const pads = step("no aperture pad among the studio's pads");
    for (const p of parts) {
      const bare = p.pads.filter((q) => !(q.layers ?? []).some((l) => /\.Cu$/.test(l)) && !q.drill && !q.slot);
      bare.length ? pads.fail(`${p.ref}: ${bare.length} pads with no copper`) : pads.ok(`${p.ref}: ${p.pads.length} pads, all on copper`);
      const want = copper[p.footprint];
      if (want !== undefined) p.pads.length === want ? pads.ok(`${p.ref}: the ${want} copper pads`) : pads.fail(`${p.ref}: ${p.pads.length} pads, want ${want}`);
      const unnumbered = p.pads.filter((q) => !q.num);
      unnumbered.length ? pads.fail(`${p.ref}: ${unnumbered.length} pads with no number`) : pads.ok(`${p.ref}: every pad numbered`);
    }

    const nets = step("no pad with no net on those parts but the library's unconnected pins");
    for (const p of parts) {
      const none = p.pads.filter((q) => !q.net);
      none.length <= 1 ? nets.ok(`${p.ref}: ${none.length} pads on no net`) : nets.fail(`${p.ref}: ${none.length} pads on no net: ${none.map((q) => q.num).join(" ")}`);
    }

    const editor = step("Ctrl+E and Update Footprint on Board keep the pads on no copper and the pads' margins");
    const json = (url, init) => fetch(url, { cache: "no-store", ...init }).then((r) => r.json());
    const cmd = (c) => json("/api/cmd", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ cmd: c, strict: false }) });
    const apertures = { "Package_TO_SOT_SMD:TDSON-8-1": 9, "Package_SON:WSON-12-1EP_3x3mm_P0.5mm_EP1.5x2.5mm": 4 };
    const copyOf = async (ref) => {
      const opened = await cmd({ op: "fp_editor", verb: "open_from_board", reference: ref });
      if (opened.ok === false) return { error: JSON.stringify(opened.message ?? opened) };
      const key = `<board>/${ref}`;
      const copy = await json(`/api/footprint?name=${encodeURIComponent(key)}`);
      const file = await fetch(`/api/footprint/export?name=${encodeURIComponent(key)}`, { cache: "no-store" }).then((r) => r.text());
      return { key, copy, file };
    };
    // the written board: each footprint's pads on no copper (`(pad "" ` on no `.Cu` layer), and every pad's uuid once
    const boardFile = async () => fetch("/api/board.kicad_pcb", { cache: "no-store" }).then((r) => r.text());
    const footprintText = (text, ref) => {
      const at = text.indexOf(`(property "Reference" "${ref}"`);
      if (at < 0) return "";
      const begin = text.lastIndexOf("\t(footprint ", at);
      const next = text.indexOf("\n\t(footprint ", at);
      return text.slice(begin, next < 0 ? text.length : next);
    };
    const padLines = (text) => text.split("\n").map((l) => l.trim()).filter((l) => l.startsWith("(pad "));
    const apertureCount = (text, ref) => padLines(footprintText(text, ref)).filter((l) => l.startsWith('(pad "" ') && !/\(layers [^)]*\.Cu"/.test(l)).length;
    const uniqueUuids = (text, what) => {
      const seen = new Set(), dup = [];
      for (const l of padLines(text)) {
        const u = /\(uuid "([^"]+)"\)/.exec(l)?.[1];
        if (u && seen.has(u)) dup.push(u);
        if (u) seen.add(u);
      }
      dup.length ? editor.fail(`${what}: pads sharing a uuid: ${dup.join(" ")}`) : editor.ok(`${what}: ${seen.size} pad uuids, each once`);
    };
    const written = await boardFile();
    uniqueUuids(written, "the board file before");
    // the nets the board file declares: a footprint saved from Ctrl+E renames none (KiCad's names of the schematic's nets, `/DRAIN`, stay)
    const netNames = (text) => text.split("\n").filter((l) => l.startsWith("\t(net ")).map((l) => /"([^"]*)"/.exec(l)?.[1] ?? "").join("|");
    const nets0 = netNames(written);
    for (const p of parts) {
      const want = apertures[p.footprint];
      if (want === undefined) continue;
      const n = apertureCount(written, p.ref);
      n === want ? editor.ok(`${p.ref}: the board file has its ${want} pads on no copper`) : editor.fail(`${p.ref}: the board file has ${n} pads on no copper, want ${want}`);
    }
    for (const p of parts) {
      const want = apertures[p.footprint];
      if (want === undefined) continue;
      const first = await copyOf(p.ref);
      if (first.error) { editor.fail(`${p.ref}: Ctrl+E: ${first.error}`); continue; }
      const bare = (c) => (c.pads ?? []).filter((q) => (q.layers ?? []).length && !q.layers.some((l) => /\.Cu$/.test(l)));
      bare(first.copy).length === want ? editor.ok(`${p.ref}: the copy has its ${want} pads on no copper`) : editor.fail(`${p.ref}: the copy has ${bare(first.copy).length} pads on no copper, want ${want}`);
      const inFile = (first.file.match(/\(pad "" /g) ?? []).length;
      inFile === want ? editor.ok(`${p.ref}: its .kicad_mod has them`) : editor.fail(`${p.ref}: its .kicad_mod has ${inFile} pads numbered "", want ${want}`);
      if (/TDSON/.test(p.footprint)) {
        const pin1 = (first.copy.pads ?? []).find((q) => q.number === "1");
        pin1?.kicad?.solder_paste_margin != null ? editor.ok(`${p.ref}: pin 1 keeps its paste margin`) : editor.fail(`${p.ref}: pin 1 lost its paste margin: ${JSON.stringify(pin1?.kicad ?? null)}`);
      }
      const saved = await cmd({ op: "fp_editor", verb: "save_to_board", footprint: first.key });
      saved.ok !== false ? editor.ok(`${p.ref}: Update Footprint on Board`) : editor.fail(`${p.ref}: Update Footprint on Board: ${JSON.stringify(saved.message ?? saved)}`);
      const again = await copyOf(p.ref);
      if (again.error) { editor.fail(`${p.ref}: Ctrl+E again: ${again.error}`); continue; }
      bare(again.copy).length === want ? editor.ok(`${p.ref}: the board still has them (Ctrl+E again)`) : editor.fail(`${p.ref}: after the save the board has ${bare(again.copy).length} pads on no copper, want ${want}`);
      const after = await boardFile();
      const m = apertureCount(after, p.ref);
      m === want ? editor.ok(`${p.ref}: after the save the board file has its ${want} pads on no copper`) : editor.fail(`${p.ref}: after the save the board file has ${m} pads on no copper, want ${want}`);
      uniqueUuids(after, `the board file after ${p.ref}'s save`);
      const nets1 = netNames(after);
      nets1 === nets0 ? editor.ok(`${p.ref}: after the save the nets keep their names (${nets0.split("|").length})`) : editor.fail(`${p.ref}: the save renamed nets: ${nets0} -> ${nets1}`);
    }
  } catch (e) {
    results.push({ name: "error", ok: false, notes: [`FAIL: ${e?.stack ?? e}`] });
  }
  check.ok = results.every((r) => r.ok);
  check.done = true;
})();
