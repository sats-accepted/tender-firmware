//! Spec 00, Boundaries & constraints: whose a demangled function is, emlit's or a library's.

/// Library functions that run a closure or future they are given, which is inlined into them.
const RUNNERS: [&str; 4] = [
    "std::sys::backtrace::__rust_begin_short_backtrace",
    "std::thread::lifecycle::spawn_unchecked",
    "tokio::runtime::runtime::Runtime::block_on",
    "tokio::runtime::task::",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Owner {
    /// The path, without generics, of emlit's function, closure or future that the frame is; for a
    /// method of an impl on a type that is not emlit's, the whole demangled name.
    Emlit(String),
    Library {
        /// Without generics.
        path: String,
        /// Whether its generics name anything of emlit's.
        over_emlits: bool,
    },
}

#[must_use]
pub fn owner(name: &str) -> Owner {
    let path = path(name);
    if is_emlits(&path) {
        return Owner::Emlit(path);
    }
    let ran = RUNNERS
        .iter()
        .any(|runner| path.starts_with(runner))
        .then(|| first_argument(name).map(self::path))
        .flatten()
        .filter(|ran| is_emlits(ran));
    match ran {
        Some(ran) => Owner::Emlit(ran),
        None if impl_names_emlit(name) => Owner::Emlit(name.to_owned()),
        None => Owner::Library {
            over_emlits: name.contains("tender_fw_"),
            path,
        },
    }
}

/// Whether `name` is a method of `<Type as Trait>` naming anything of emlit's: emlit may have
/// written that impl, and one in doubt counts as emlit's.
fn impl_names_emlit(name: &str) -> bool {
    qualified(name)
        .is_some_and(|(inside, _)| self_type(inside) != inside && inside.contains("tender_fw_"))
}

/// What is inside the `<...>` that a name such as `<Type>::method` opens with, and what follows.
fn qualified(name: &str) -> Option<(&str, &str)> {
    let inner = name.strip_prefix('<')?;
    let at = closing(inner)?;
    Some((inner.get(..at)?, inner.get(at.saturating_add(1)..)?))
}

fn is_emlits(path: &str) -> bool {
    path.starts_with("tender_fw_")
}

/// The index of the `>` that closes the `<` which `text` follows.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0_u32;
    let mut arrow = false;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'<' => depth = depth.saturating_add(1),
            // Not the `>` of a function type's `->`.
            b'>' if !arrow => match depth.checked_sub(1) {
                Some(left) => depth = left,
                None => return Some(at),
            },
            _ => {}
        }
        arrow = byte == b'-';
    }
    None
}

/// `text` with every `<...>` left out, and the `::` that led to each.
fn without_generics(text: &str) -> String {
    let mut kept = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('<') {
        kept.push_str(before.strip_suffix("::").unwrap_or(before));
        rest = closing(after)
            .and_then(|at| after.get(at.saturating_add(1)..))
            .unwrap_or_default();
    }
    kept.push_str(rest);
    kept
}

/// The function's path: a `<Type>::method` or `<Type as Trait>::method` is `Type`'s `method`.
fn path(name: &str) -> String {
    match qualified(name) {
        Some((inside, after)) => {
            let own = self_type(inside).trim_start_matches("dyn ");
            format!("{}{}", path(own), without_generics(after))
        }
        None => without_generics(name),
    }
}

/// Whether every `<` in `text` is closed in it.
fn balanced(text: &str) -> bool {
    text.matches('<').count() + text.matches("->").count() == text.matches('>').count()
}

/// `Type` of `Type as Trait`, the `as` being the one outside any generics.
fn self_type(inside: &str) -> &str {
    inside
        .match_indices(" as ")
        .find(|(at, _)| inside.get(..*at).is_some_and(balanced))
        .and_then(|(at, _)| inside.get(..at))
        .unwrap_or(inside)
}

/// The first type given to the first generic argument list, one that follows a name or `::`.
fn first_argument(name: &str) -> Option<&str> {
    let (at, _) = name.match_indices('<').find(|(at, _)| {
        name.get(..*at)
            .and_then(|before| before.chars().next_back())
            .is_some_and(|last| last == ':' || last == '_' || last.is_ascii_alphanumeric())
    })?;
    let after = name.get(at.saturating_add(1)..)?;
    let list = after.get(..closing(after)?)?;
    let end = list
        .match_indices(", ")
        .find(|(at, _)| list.get(..*at).is_some_and(balanced))
        .map_or(list.len(), |(at, _)| at);
    list.get(..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emlits(path: &str) -> Owner {
        Owner::Emlit(path.to_owned())
    }

    fn library(path: &str, over_emlits: bool) -> Owner {
        Owner::Library {
            path: path.to_owned(),
            over_emlits,
        }
    }

    #[test]
    fn emlits_functions_and_methods_are_named_without_generics() {
        assert_eq!(
            owner("tender_fw_esp32p4::bring_up"),
            emlits("tender_fw_esp32p4::bring_up")
        );
        assert_eq!(
            owner("tender_fw_esp32p4::node::run::<tender_fw_esp32p4::run::{closure#0}>"),
            emlits("tender_fw_esp32p4::node::run")
        );
        assert_eq!(
            owner(
                "<tender_fw_ui::setup::Networks as core::convert::From<tender_fw_wifi::Scan>>::from"
            ),
            emlits("tender_fw_ui::setup::Networks::from")
        );
        assert_eq!(
            owner("<tender_fw_ui::model::Model>::answered"),
            emlits("tender_fw_ui::model::Model::answered")
        );
    }

    #[test]
    fn a_runners_frame_is_the_closure_or_future_of_emlits_it_runs() {
        assert_eq!(
            owner(
                "<std::thread::lifecycle::spawn_unchecked<tender_fw_esp32p4::start_ui::{closure#0}, ()>\
                 ::{closure#1} as core::ops::function::FnOnce<()>>::call_once::{shim:vtable#0}"
            ),
            emlits("tender_fw_esp32p4::start_ui::{closure#0}")
        );
        assert_eq!(
            owner(
                "tokio::runtime::task::raw::poll::<tender_fw_esp32p4::node::follow::{closure#0}, \
                 alloc::sync::Arc<tokio::Handle>>"
            ),
            emlits("tender_fw_esp32p4::node::follow::{closure#0}")
        );
        assert_eq!(
            owner(
                "<tokio::runtime::runtime::Runtime>::block_on::<tender_fw_esp32p4::node::f::{closure#0}>"
            ),
            emlits("tender_fw_esp32p4::node::f::{closure#0}")
        );
    }

    #[test]
    fn an_impl_naming_emlit_is_emlits_whatever_its_self_type() {
        let impls = [
            "<alloc::vec::Vec<u8> as core::convert::From<&tender_fw_seed::Stored>>::from",
            "<core::option::Option<u8> as tender_fw_ui::setup::Show>::show",
            "<&tender_fw_ui::setup::Networks as core::iter::IntoIterator>::into_iter",
            "<[tender_fw_wifi::AccessPoint] as tender_fw_ui::T>::f",
        ];
        let owners: Vec<Owner> = impls
            .into_iter()
            .chain(["<dyn tender_fw_ui::T>::f"])
            .map(owner)
            .collect();
        let expected: Vec<Owner> = impls
            .into_iter()
            .chain(["tender_fw_ui::T::f"])
            .map(emlits)
            .collect();
        assert_eq!(owners, expected);
    }

    #[test]
    fn a_librarys_generic_over_emlits_types_stays_the_librarys() {
        assert_eq!(
            owner(
                "tender_node::build_and_start::<ldk_node::VssStore, \
                 <tender_fw_esp32p4::node::FailStopCell>::handler::{closure#0}>"
            ),
            library("tender_node::build_and_start", true)
        );
        assert_eq!(
            owner(
                "tokio::runtime::task::raw::poll::<tokio::Blocking<<tender_node::Wallet>\
                 ::launched<tender_fw_esp32p4::F>>, fn(u8) -> u8>"
            ),
            library("tokio::runtime::task::raw::poll", true)
        );
        assert_eq!(
            owner("<[tender_fw_wifi::AccessPoint]>::sort_by_key::<i8, fn(&u8) -> i8>"),
            library("[tender_fw_wifi::AccessPoint]::sort_by_key", true)
        );
        assert_eq!(
            owner("<lightning::PeerManager<fn() -> u8> as core::Drop>::drop"),
            library("lightning::PeerManager::drop", false)
        );
    }
}
