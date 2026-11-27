//! FreeRouting 2.x's via price for nets of SMD pads only
//! (`AutorouteControl.rebuildViaInfo`: a tenth of v1.9's), checked against
//! what FreeRouting 2.5.0 routes on the DSN `design::to_dsn` writes of
//! `tests/design/opamp_bottom4` (`-mp 1`, fanout off, one thread):
//!
//! - its first connection, VCC, runs B.Cu -> In2.Cu -> F.Cu, two vias;
//!   v1.9 (and the port without the discount) runs B.Cu -> F.Cu, one via,
//!   and winds round on F.Cu instead;
//! - its first pass leaves no connection missing; v1.9's leaves two.

use std::path::Path;

use eda_freeroute::autoroute::batch::{autoroute_item, pass_items, pure_smd_net, remove_pass_tails};
use eda_freeroute::autoroute::optimize::incomplete_count;
use eda_freeroute::design::board_from_design;
use eda_freeroute::routing::RoutingBoard;

fn board() -> RoutingBoard {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/design/opamp_bottom4");
    let design: eda_model::ir::Design = serde_json::from_str(&std::fs::read_to_string(dir.join("design.json")).unwrap()).unwrap();
    let model: eda_model::ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(dir.join("intent.yaml")).unwrap()).unwrap();
    RoutingBoard::new(board_from_design(&design, &model, &model.board).unwrap())
}

/// The first pass, item by item: the layers of the first connection's
/// traces, and the connections missing after it.
fn first_pass(discount: bool) -> (Vec<i32>, usize) {
    let mut rb = board();
    rb.smd_via_discount = discount;
    let mut first_layers = None;
    for item in pass_items(&rb) {
        for net in rb.item(item).nets.clone() {
            let r = autoroute_item(&mut rb, item, net, 1);
            if first_layers.is_none() {
                first_layers = Some(r.located.expect("the first connection is found").traces.iter().map(|t| t.layer).collect());
            }
        }
    }
    remove_pass_tails(&mut rb);
    (first_layers.unwrap(), incomplete_count(&rb))
}

#[test]
fn smd_nets_take_cheap_vias_as_freerouting_2_does() {
    assert_eq!(first_pass(true), (vec![3, 2, 0], 0), "FreeRouting 2.5.0: B.Cu, In2.Cu, F.Cu; nothing missing");
}

#[test]
fn without_the_discount_the_pass_is_v19s() {
    assert_eq!(first_pass(false), (vec![3, 0], 2), "FreeRouting v1.9: B.Cu, F.Cu; two missing");
}

#[test]
fn a_net_is_pure_smd_until_copper_joins_it() {
    let mut rb = board();
    let item = pass_items(&rb)[0];
    let net = rb.item(item).nets[0];
    assert!(pure_smd_net(&rb, net), "VCC is SMD pads only before routing");
    autoroute_item(&mut rb, item, net, 1);
    assert!(!pure_smd_net(&rb, net), "its traces and vias are no SMD pins");
}
