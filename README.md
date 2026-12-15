# agentic-eda

A KiCad port: a Rust engine and CLI (`eda`) plus a browser studio laid out like KiCad's editors (PCB, schematic, footprint, symbol, 3D). AI agents drive it through the CLI and `POST /api/cmd`; a person watches and edits live in the studio. KiCad's own `kicad-cli` is the DRC/ERC engine.

## Set up on a Mac

### 1. Install the tools

- **Rust:** `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`
- **Node 20+:** `brew install node`
- **KiCad nightly (10.99):** from kicad.org, Download > macOS > Nightly builds. Drag the `KiCad` folder into `/Applications`, so `kicad-cli` is at `/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli`. The stable 9.x release is too old.
- **ngspice** (optional, for the simulator): `brew install ngspice`

### 2. Clone and build

```bash
git clone https://github.com/El-Guapo2024/agentic-eda.git
cd agentic-eda
cargo build --release -p eda-cli
(cd web/studio && npm ci && npm run build)
```

The first Rust build takes a while (about 10-20 minutes). Rebuild both the binary and `web/studio/dist` together after every `git pull`.

### 3. Make a folder for your boards, outside this repo

Keep your boards in their own git repo and push it somewhere, so a board never lives only on one machine. (`work/` in this repo is gitignored scratch: anything there is not backed up.)

```bash
mkdir -p ~/designs/eda
git -C ~/designs init
```

Start a blank board, or one from an example:

```bash
target/release/eda workspace new myboard --workspace ~/designs/eda
target/release/eda board new examples/ldo.yaml -o ~/designs/eda/ldo
```

A new board's parts start off the board; placing and routing them is the agent's job (step 5).

### 4. Run the studio

```bash
target/release/eda board serve --workspace ~/designs/eda -C ~/designs/eda/ldo --port 8766 --ui web/studio/dist
```

Open http://localhost:8766. File > Open Project switches between the boards in `~/designs/eda`.

### 5. Use it with Claude Code

Open Claude Code in this folder. `CLAUDE.md` has the rules agents follow (KiCad's behaviour, datasheets first, parts from data, ERC/DRC after every change). Then ask for a board, for example "design a 3.3 V LDO board from a USB-C input and open it in the studio".

### Optional: JLC parts database

For part search by stock and price, download yaqwsx's free jlcparts database (about 440 MB zipped, a few GB unzipped):

```bash
mkdir -p ~/src/jlcparts && cd ~/src/jlcparts
for f in cache.zip cache.z01 cache.z02 cache.z03 cache.z04 cache.z05 cache.z06 cache.z07 cache.z08; do
  curl -fLO https://yaqwsx.github.io/jlcparts/data/$f
done
cat cache.z0* cache.zip > full.zip && unzip full.zip
```

Then `python3 tools/parts/jlc_query.py --basic --min-stock 1000 LDO 3.3V` from this repo.

## More

- `docs/HANDOFF.md`: where the work stands
- `docs/ARCHITECTURE.md`: how it is built
- `docs/PARTS-CACHE.md`: the KiCad library index (`eda parts`)

License: GPL-3.0 (see `LICENSE`).
