//! Route one batch pass of a placed design, as FreeRouting's
//! `BatchAutorouter` routes its first pass, item by item, for comparing
//! with FreeRouting itself on the DSN [`eda_freeroute::design::to_dsn`]
//! writes of the same design:
//!
//!   cargo run --release -p eda-freeroute --example pass1 -- design.json intent.yaml [passes] [board.dsn]
//!
//! `PASS1_ITEMS=1` lists each item's result and the traces it found;
//! `PASS1_V19=1` prices vias as FreeRouting v1.9 does (no SMD-net discount).
//!
//! Prints one line per item (id, net, result, ripped, ms), then the pass's
//! counts and the connections still missing (`RatsNest.incomplete_count`,
//! FreeRouting's "unrouted").

use std::time::Instant;

use eda_freeroute::autoroute::batch::{autoroute_item, pass_items, remove_pass_tails, RouteResult};
use eda_freeroute::autoroute::optimize::{cumulative_trace_length, incomplete_count, via_count};
use eda_freeroute::design::board_from_design;
use eda_freeroute::routing::RoutingBoard;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let design: eda_model::ir::Design = serde_json::from_str(&std::fs::read_to_string(&args[1]).expect("read the design")).expect("parse the design");
    let model: eda_model::ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(&args[2]).expect("read the intent")).expect("parse the intent");
    let passes: i32 = args.get(3).map_or(1, |a| a.parse().expect("a number of passes"));
    if let Some(dsn) = args.get(4) {
        std::fs::write(dsn, eda_freeroute::design::to_dsn(&design, &model, &model.board).expect("a DSN")).expect("write the DSN");
    }
    let board = board_from_design(&design, &model, &model.board).expect("a board");
    let mut rb = RoutingBoard::new(board);
    // As `route_design` routes; PASS1_V19=1 for FreeRouting v1.9's via price.
    rb.smd_via_discount = std::env::var_os("PASS1_V19").is_none();
    println!("start: incomplete {}", incomplete_count(&rb));
    let verbose = std::env::var_os("PASS1_ITEMS").is_some();
    for pass_no in 1..=passes {
        let items = pass_items(&rb);
        let t0 = Instant::now();
        let (mut routed, mut failed, mut ripped_total) = (0, 0, 0);
        for &item in &items {
            let id = rb.item(item).id;
            for net in rb.item(item).nets.clone() {
                let t = Instant::now();
                let r = autoroute_item(&mut rb, item, net, pass_no);
                match r.result {
                    RouteResult::Routed | RouteResult::AlreadyConnected => routed += 1,
                    _ => failed += 1,
                }
                ripped_total += r.ripped.len();
                if verbose {
                    println!("item {id} net {net} {} ripped {:?} id_max {} {:.1}ms", r.result.name(), r.ripped.iter().map(|&i| rb.item(i).id).collect::<Vec<_>>(), rb.id_max(), t.elapsed().as_secs_f64() * 1000.0);
                    if let Some(l) = &r.located {
                        for t in &l.traces {
                            println!("  trace layer {} corners {} start {:?} end {:?}", t.layer, t.corners.len(), t.corners.first(), t.corners.last());
                        }
                    }
                }
            }
        }
        let before_tails = incomplete_count(&rb);
        remove_pass_tails(&mut rb);
        println!(
            "pass {pass_no}: {} items, {routed} routed, {failed} not routed, {ripped_total} ripped, {:.1}s; incomplete {before_tails} before tails, {} after; {} vias, {:.1} mm",
            items.len(),
            t0.elapsed().as_secs_f64(),
            incomplete_count(&rb),
            via_count(&rb),
            cumulative_trace_length(&rb) / 10_000.0
        );
    }
}
