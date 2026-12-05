//! What a click in a viewport does to the document's selection: the rules a click in the
//! Outliner follows (`nextSelection` in the UI's `inspector/multi.ts`), on JSON pointers.

use crate::viewport_input::Pick;

/// The selection (pointers in one document, the last the primary one) after a click that hit
/// `hit` (`None`: nothing there).
///
/// - Replace: what was hit, alone; nothing hit clears the selection.
/// - Toggle (Ctrl): adds it or takes it out; nothing hit keeps the selection.
/// - Range (Shift): the run between siblings of one list from the primary item; otherwise as
///   a plain click.
pub(crate) fn next_selection(current: &[String], hit: Option<&str>, pick: Pick) -> Vec<String> {
    let Some(hit) = hit else {
        return match pick {
            Pick::Replace => Vec::new(),
            Pick::Toggle | Pick::Range => current.to_vec(),
        };
    };
    match pick {
        Pick::Toggle => {
            if current.iter().any(|p| p == hit) {
                current.iter().filter(|p| *p != hit).cloned().collect()
            } else {
                let mut next = current.to_vec();
                next.push(hit.to_owned());
                next
            }
        }
        Pick::Range => current
            .last()
            .and_then(|anchor| run(anchor, hit))
            .unwrap_or_else(|| vec![hit.to_owned()]),
        Pick::Replace => vec![hit.to_owned()],
    }
}

/// The entries from `anchor` to `hit` when both are entries of one list (`/a/b/2`, `/a/b/5`).
fn run(anchor: &str, hit: &str) -> Option<Vec<String>> {
    let (parent, from) = anchor.rsplit_once('/')?;
    let (other, to) = hit.rsplit_once('/')?;
    if parent != other {
        return None;
    }
    let (from, to): (usize, usize) = (from.parse().ok()?, to.parse().ok()?);
    let indices: Vec<usize> = if from <= to {
        (from..=to).collect()
    } else {
        (to..=from).rev().collect()
    };
    Some(
        indices
            .into_iter()
            .map(|i| format!("{parent}/{i}"))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|p| (*p).to_owned()).collect()
    }

    #[test]
    fn clicks_select_as_the_outliner_does() {
        let one = s(&["/settings/scenes/1"]);
        assert_eq!(
            next_selection(&one, Some("/settings/scenes/2"), Pick::Replace),
            s(&["/settings/scenes/2"])
        );
        assert_eq!(next_selection(&one, None, Pick::Replace), s(&[]));
        assert_eq!(next_selection(&one, None, Pick::Toggle), one);
        assert_eq!(
            next_selection(&one, Some("/settings/scenes/0"), Pick::Toggle),
            s(&["/settings/scenes/1", "/settings/scenes/0"])
        );
        assert_eq!(
            next_selection(&one, Some("/settings/scenes/1"), Pick::Toggle),
            s(&[])
        );
        assert_eq!(
            next_selection(&one, Some("/settings/scenes/3"), Pick::Range),
            s(&[
                "/settings/scenes/1",
                "/settings/scenes/2",
                "/settings/scenes/3"
            ])
        );
        assert_eq!(
            next_selection(
                &s(&["/settings/scenes/2"]),
                Some("/settings/scenes/0"),
                Pick::Range
            ),
            s(&[
                "/settings/scenes/2",
                "/settings/scenes/1",
                "/settings/scenes/0"
            ])
        );
        // Not siblings: a plain click.
        assert_eq!(
            next_selection(&one, Some("/settings/lighting/lights/0"), Pick::Range),
            s(&["/settings/lighting/lights/0"])
        );
        assert_eq!(
            next_selection(&[], Some("/settings/scenes/0"), Pick::Range),
            s(&["/settings/scenes/0"])
        );
    }
}
