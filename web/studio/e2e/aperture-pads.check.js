// Aperture pads check (docs/parity/findings/dog-board-todo.md, task-aperture-pads): a board whose parts are on library footprints with pads on no copper layer
// (`Package_TO_SOT_SMD:TDSON-8-1`'s eight paste windows and drain mask opening, `Package_SO:HTSSOP-28-1EP_..`'s and `Package_SON:WSON-12-1EP_..`'s paste windows,
// all numbered "") loads and draws, and those pads are not among the studio's pads: they have no copper and no net (`PAD::IsAperturePad`, `CN_LIST::Add( PAD* )`),
// so they are in no pad list, take no part in the ratsnest and show as no unconnected pad. The board file the studio writes has them (the Rust tests hold that).
// Runs on a served board with such a part (tools/run-all-checks.sh makes one from web/studio/e2e/aperture-pads-board.yaml; a copy of a real board works too). Nothing is edited.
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
  } catch (e) {
    results.push({ name: "error", ok: false, notes: [`FAIL: ${e?.stack ?? e}`] });
  }
  check.ok = results.every((r) => r.ok);
  check.done = true;
})();
