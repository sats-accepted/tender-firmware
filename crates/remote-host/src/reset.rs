//! Spec 05, The host program: what is done with the board held in reset.

/// Runs `during` if `hold` succeeds, and `release` however they end; gives the first error.
pub fn while_held<C, E>(
    context: &mut C,
    hold: impl FnOnce(&mut C) -> Result<(), E>,
    during: impl FnOnce(&mut C) -> Result<(), E>,
    release: impl FnOnce(&mut C) -> Result<(), E>,
) -> Result<(), E> {
    let outcome = hold(context).and_then(|()| during(context));
    let let_go = release(context);
    outcome.and(let_go)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The calls made and the result, with the calls in `failing` failing under their names.
    fn ran(failing: &[&'static str]) -> (Vec<&'static str>, Result<(), &'static str>) {
        let call = |name: &'static str| {
            move |calls: &mut Vec<&'static str>| {
                calls.push(name);
                failing.contains(&name).then_some(name).map_or(Ok(()), Err)
            }
        };
        let mut calls = Vec::new();
        let result = while_held(&mut calls, call("hold"), call("during"), call("release"));
        (calls, result)
    }

    #[test]
    fn a_held_board_is_let_go_on_every_path() {
        let all = vec!["hold", "during", "release"];
        assert_eq!(ran(&[]), (all.clone(), Ok(())));
        assert_eq!(ran(&["during"]), (all.clone(), Err("during")));
        assert_eq!(ran(&["during", "release"]), (all.clone(), Err("during")));
        assert_eq!(ran(&["release"]), (all, Err("release")));
        // A hold that failed partway may have left the board held.
        assert_eq!(
            ran(&["hold", "release"]),
            (vec!["hold", "release"], Err("hold"))
        );
    }
}
