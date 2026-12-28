use crate::Draw;

/// Capture policy for a placement, independent of its texture and opacity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Privacy {
    /// Includes inherited restrictions from ancestors omitted from the plan.
    pub private: bool,

    /// Index in `Plan::draws`, in either stacking direction. A missing or
    /// cyclic reference denies capture of the entire dependent branch.
    pub parent: Option<usize>,
}

/// Resolve one immutable capture snapshot before acquiring or sampling draws.
/// A set bit requires an opaque placeholder, including for the trailing cursor.
pub(crate) fn redactions(draws: &[Draw<'_>], cursor: Option<Draw<'_>>) -> Vec<bool> {
    redactions_with(draws, cursor, &[])
}

/// An outgoing snapshot can be denied independently of its original draw.
/// Apply that restriction at the ancestor, not just to its final mask bit.
pub(crate) fn redactions_with(
    draws: &[Draw<'_>],
    cursor: Option<Draw<'_>>,
    force: &[bool],
) -> Vec<bool> {
    resolve(
        draws.len(),
        |i| draws[i].privacy,
        cursor.map(|d| d.privacy),
        force,
    )
}

fn resolve(
    count: usize,
    at: impl Fn(usize) -> Privacy,
    cursor: Option<Privacy>,
    force: &[bool],
) -> Vec<bool> {
    let mut visited = vec![false; count];
    let mut denied = vec![true; count + usize::from(cursor.is_some())];
    for start in 0..count {
        if visited[start] {
            continue;
        }
        // Mark each new node denied until the walk reaches a permitted root
        // or an already permitted chain. Re-entering the walk fails closed.
        let mut next = Some(start);
        let blocked = loop {
            let Some(i) = next else { break false };
            if i >= count {
                break true;
            }
            if visited[i] {
                break denied[i];
            }
            visited[i] = true;
            let policy = at(i);
            if policy.private || force.get(i) == Some(&true) {
                break true;
            }
            next = policy.parent;
        };
        if !blocked {
            // Retrace only the new prefix. Each node is read at most twice,
            // without recursion or a per-transient allocation.
            let mut next = Some(start);
            while let Some(i) = next {
                if !denied[i] {
                    break;
                }
                denied[i] = false;
                next = at(i).parent;
            }
        }
    }
    if let Some(cursor) = cursor {
        denied[count] = cursor.private || cursor.parent.is_some_and(|i| i >= count || denied[i]);
    }
    denied
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child(parent: usize) -> Privacy {
        Privacy {
            private: false,
            parent: Some(parent),
        }
    }

    #[test]
    fn nested_transients_and_cursor_follow_each_policy_snapshot() {
        let public = Privacy::default();
        let mut draws = [child(2), public, child(3), public, child(2), child(1)];
        for private in [false, true, false, true] {
            draws[3].private = private;
            let masks = resolve(draws.len(), |i| draws[i], Some(child(0)), &[]);
            assert_eq!(
                masks,
                [private, false, private, private, private, false, private]
            );
        }
        draws[3].private = false;
        draws[2].private = true;
        assert_eq!(
            resolve(draws.len(), |i| draws[i], Some(child(1)), &[]),
            [true, false, true, false, true, false, false]
        );
    }

    #[test]
    fn snapshot_restriction_reaches_descendants_and_cursor_not_siblings() {
        let draws = [child(2), child(3), child(3), Privacy::default(), child(0)];
        let masks = |force: &[bool]| resolve(draws.len(), |i| draws[i], Some(child(4)), force);
        assert_eq!(
            masks(&[false, false, true]),
            [true, false, true, false, true, true]
        );
        assert_eq!(masks(&[]), [false; 6]);
    }

    #[test]
    fn cycles_and_missing_ancestors_never_resolve_to_cursor_or_public() {
        let draws = [child(2), child(2), child(1), child(5), Privacy::default()];
        assert_eq!(
            resolve(draws.len(), |i| draws[i], Some(child(usize::MAX)), &[]),
            [true, true, true, true, false, true]
        );
        assert_eq!(
            resolve(
                0,
                |_| unreachable!(),
                Some(Privacy {
                    private: true,
                    parent: None
                }),
                &[]
            ),
            [true]
        );
    }
}
