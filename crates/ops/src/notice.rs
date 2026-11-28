//! What KiCad tells the user after a command that worked: `EDA_BASE_FRAME::ShowInfoBarMsg` and the `wxLogMessage` lines a tool logs along the way
//! (`EDIT_TOOL::BooleanPolygons`' "Some of the polygons could not be merged.", `BOARD_EDITOR_CONTROL::ZoneMerge`'s "Some zones did not intersect and
//! were not merged."). A verb notes its message here while it runs; whoever ran the command takes them after it (the studio's `/api/cmd` reply carries
//! them as `info`). Kept per thread: one request runs one command on its own thread, and a message never outlives the command it belongs to
//! ([`clear`] before, [`take`] after).

use std::cell::RefCell;

thread_local! {
    static NOTICES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static DRC_VIOLATION: RefCell<Option<String>> = const { RefCell::new(None) };
    static CREATED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static COURTYARD_OVERLAPS: RefCell<Vec<(String, Vec<String>)>> = const { RefCell::new(Vec::new()) };
}

/// Note the courtyard conflicts a move left (each moved footprint with the footprints its courtyard overlaps: `crate::Board::courtyard_overlaps`), as KiCad's move
/// tool shows them while it moves (`DRC_INTERACTIVE_COURTYARD_CLEARANCE`). The move is not refused; the studio's `/api/cmd` reply carries them as `collides`.
pub fn note_courtyard_overlaps(overlaps: Vec<(String, Vec<String>)>) {
    COURTYARD_OVERLAPS.with(|n| *n.borrow_mut() = overlaps);
}

/// The courtyard conflicts noted since [`clear`], and forget them.
pub fn take_courtyard_overlaps() -> Vec<(String, Vec<String>)> {
    COURTYARD_OVERLAPS.with(|n| std::mem::take(&mut *n.borrow_mut()))
}

/// Note the id of an item the command running on this thread made (KiCad gives every item its `KIID` as it is made: `EDA_ITEM::m_Uuid`), so whoever sent the
/// command can name it in the next one -- edit or delete the label it just placed. The studio's `/api/cmd` reply carries them as `created`. An id noted twice
/// (a command run again on the same design makes the same one) is listed once.
pub fn note_created(id: impl Into<String>) {
    let id = id.into();
    if id.is_empty() {
        return;
    }
    CREATED.with(|n| {
        let mut n = n.borrow_mut();
        if !n.contains(&id) {
            n.push(id);
        }
    });
}

/// The ids noted by [`note_created`] since [`clear`], in order, and forget them.
pub fn take_created() -> Vec<String> {
    CREATED.with(|n| std::mem::take(&mut *n.borrow_mut()))
}

/// Note the error KiCad shows in the info bar as a DRC violation (`ShowInfoBarError( .., WX_INFOBAR::MESSAGE_TYPE::DRC_VIOLATION )`) while the command still
/// did its work: Draw Via's "Via location violates DRC." with the router's Allow DRC violations on. The studio's `/api/cmd` reply carries it as
/// `drc_violation`; a reply without it after a via is placed dismisses a standing one (`infobar->Dismiss()` of a `DRC_VIOLATION` bar).
pub fn note_drc_violation(message: impl Into<String>) {
    let message = message.into();
    DRC_VIOLATION.with(|n| *n.borrow_mut() = Some(message));
}

/// The DRC violation noted since [`clear`], and forget it.
pub fn take_drc_violation() -> Option<String> {
    DRC_VIOLATION.with(|n| n.borrow_mut().take())
}

/// Note a message for the command running on this thread; the same message twice is said once.
pub fn note(message: impl Into<String>) {
    let message = message.into();
    NOTICES.with(|n| {
        let mut n = n.borrow_mut();
        if !n.contains(&message) {
            n.push(message);
        }
    });
}

/// Forget what an earlier command noted.
pub fn clear() {
    NOTICES.with(|n| n.borrow_mut().clear());
    DRC_VIOLATION.with(|n| *n.borrow_mut() = None);
    CREATED.with(|n| n.borrow_mut().clear());
    COURTYARD_OVERLAPS.with(|n| n.borrow_mut().clear());
}

/// The messages noted since [`clear`], in order, and forget them.
pub fn take() -> Vec<String> {
    NOTICES.with(|n| std::mem::take(&mut *n.borrow_mut()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_message_is_said_once_and_taken_once() {
        super::clear();
        super::note("a");
        super::note("b");
        super::note("a");
        assert_eq!(super::take(), vec!["a".to_string(), "b".to_string()]);
        assert!(super::take().is_empty());
    }

    #[test]
    fn a_created_id_is_listed_once_and_cleared() {
        super::clear();
        super::note_created("lbl_a");
        super::note_created("");
        super::note_created("lbl_a");
        assert_eq!(super::take_created(), vec!["lbl_a".to_string()]);
        super::note_created("lbl_b");
        super::clear();
        assert!(super::take_created().is_empty());
    }
}
