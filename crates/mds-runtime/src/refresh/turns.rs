//! Which values are below a redirect that turned to another address, and since when. An
//! answer from before that turn is not shown.

use std::collections::{HashMap, HashSet};

use mds::RequestId;

/// The redirects that one entry follows, as the core counts them.
const MAX_HOPS: usize = 5;

/// What the turns depend on, for one named request.
pub(super) struct Hop {
    pub(super) id: RequestId,
    pub(super) url: String,
    /// The address that its stored answer redirects to.
    pub(super) target: Option<String>,
    /// The order number since which it redirects there; 0: it never turned.
    pub(super) turned: u64,
}

/// The requests of one URL, and where their answers redirect to.
#[derive(Default)]
struct Address<'a> {
    ids: Vec<RequestId>,
    targets: HashSet<&'a str>,
}

/// For each request in the chain of a redirect that turned, the latest turn. A chain
/// follows each request of an address, and each target that one of them has.
///
/// The work grows with the number of hops times [`MAX_HOPS`]: each step of the chains
/// takes each address once, with the latest turn that reaches it.
pub(super) fn latest(hops: &[Hop]) -> HashMap<RequestId, u64> {
    let mut addresses: HashMap<&str, Address> = HashMap::new();
    // The addresses that the next step of the chains reaches, and the turn of each.
    let mut reached: HashMap<&str, u64> = HashMap::new();
    for hop in hops {
        let address = addresses.entry(&hop.url).or_default();
        address.ids.push(hop.id);
        let Some(target) = &hop.target else { continue };
        address.targets.insert(target);
        if hop.turned > 0 {
            let turn = reached.entry(target).or_default();
            *turn = hop.turned.max(*turn);
        }
    }
    let mut latest: HashMap<RequestId, u64> = HashMap::new();
    for _ in 0..MAX_HOPS {
        let mut next: HashMap<&str, u64> = HashMap::new();
        for (url, turn) in reached {
            let Some(address) = addresses.get(url) else {
                continue;
            };
            for &id in &address.ids {
                let before = latest.entry(id).or_default();
                *before = turn.max(*before);
            }
            for &target in &address.targets {
                let before = next.entry(target).or_default();
                *before = turn.max(*before);
            }
        }
        reached = next;
    }
    latest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(number: usize) -> RequestId {
        RequestId::parse_hex(&format!("{number:064x}")).unwrap()
    }

    /// The request `number` of `url`, whose answer redirects to `target`.
    fn hop(number: usize, url: &str, target: Option<&str>, turned: u64) -> Hop {
        Hop {
            id: id(number),
            url: url.to_owned(),
            target: target.map(str::to_owned),
            turned,
        }
    }

    /// The same rule, one value at a time: slow, and plain to read.
    fn turned_above(hops: &[Hop], of: RequestId) -> u64 {
        let mut latest = 0;
        for from in hops {
            if from.turned <= latest {
                continue;
            }
            let mut next = from.target.as_ref();
            for _ in 0..MAX_HOPS {
                let Some(url) = next.take() else { break };
                for to in hops.iter().filter(|to| to.url == *url) {
                    if to.id == of {
                        latest = from.turned;
                    }
                    next = next.or(to.target.as_ref());
                }
            }
        }
        latest
    }

    /// Each request of `hops` has the turn that the slow rule gives it.
    #[track_caller]
    fn agrees(hops: &[Hop]) -> Vec<u64> {
        let fast = latest(hops);
        let turns: Vec<u64> = hops
            .iter()
            .map(|hop| fast.get(&hop.id).copied().unwrap_or(0))
            .collect();
        let slow: Vec<u64> = hops.iter().map(|hop| turned_above(hops, hop.id)).collect();
        assert_eq!(turns, slow);
        turns
    }

    #[test]
    fn a_chain_takes_the_turn_as_far_as_an_entry_follows() {
        let chain: Vec<Hop> = (0..8)
            .map(|n| {
                let turned = if n == 0 { 9 } else { 0 };
                hop(n, &format!("/{n}"), Some(&format!("/{}", n + 1)), turned)
            })
            .collect();
        assert_eq!(agrees(&chain), [0, 9, 9, 9, 9, 9, 0, 0]);
    }

    #[test]
    fn a_loop_ends_and_holds_its_start() {
        let own = [hop(0, "/a", Some("/a"), 4)];
        assert_eq!(agrees(&own), [4]);
        let pair = [hop(0, "/a", Some("/b"), 4), hop(1, "/b", Some("/a"), 0)];
        assert_eq!(agrees(&pair), [4, 4]);
        let turned = [hop(0, "/a", Some("/b"), 4), hop(1, "/b", Some("/a"), 7)];
        assert_eq!(agrees(&turned), [7, 7]);
    }

    #[test]
    fn a_target_of_two_redirects_takes_the_later_turn() {
        let hops = [
            hop(0, "/x", Some("/t"), 3),
            hop(1, "/y", Some("/t"), 8),
            hop(2, "/t", Some("/u"), 5),
            hop(3, "/u", None, 0),
        ];
        assert_eq!(agrees(&hops), [0, 0, 8, 8]);
        let two_of_one_address = [
            hop(0, "/x", Some("/t"), 3),
            hop(1, "/t", None, 0),
            hop(2, "/t", Some("/u"), 0),
            hop(3, "/u", None, 0),
        ];
        assert_eq!(agrees(&two_of_one_address), [0, 3, 3, 3]);
    }

    #[test]
    fn a_target_counts_from_when_it_is_named_and_a_value_that_goes_counts_no_more() {
        let mut hops = vec![hop(0, "/a", Some("/b"), 6), hop(1, "/c", None, 0)];
        assert_eq!(agrees(&hops), [0, 0]);
        // `/b` is named now, and leads to `/c`, which was named before.
        hops.push(hop(2, "/b", Some("/c"), 0));
        assert_eq!(agrees(&hops), [0, 6, 6]);
        hops.remove(2);
        assert_eq!(agrees(&hops), [0, 0]);
        hops.remove(0);
        assert_eq!(agrees(&hops), [0]);
    }

    /// Each address has at most one target here, so the slow rule has one result.
    #[test]
    fn many_graphs_give_the_same_turns_as_the_slow_rule() {
        for seed in 1..400_u64 {
            let mut state = seed;
            // At most this range, so the casts lose nothing.
            let mut pick = |below: u64| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                (state >> 33) % below
            };
            let addresses = 2 + pick(12);
            let targets: Vec<Option<u64>> = (0..addresses)
                .map(|_| (pick(4) > 0).then(|| pick(addresses)))
                .collect();
            let hops: Vec<Hop> = (0..(2 + pick(16)) as usize)
                .map(|number| {
                    let url = pick(addresses);
                    let target = targets[url as usize].map(|to| format!("/{to}"));
                    let turned = if target.is_some() && pick(3) == 0 {
                        1 + pick(20)
                    } else {
                        0
                    };
                    hop(number, &format!("/{url}"), target.as_deref(), turned)
                })
                .collect();
            agrees(&hops);
        }
    }
}
