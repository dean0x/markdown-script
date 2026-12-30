//! A live folder with its values, a clock that the test turns, and a compile of a page
//! that takes each answer from the values, as a host does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mds::{
    compile_step_virtual_fs, list_sends_virtual_fs, AllowItem, CompileOptions, CompiledOutput,
    FetchContext, FetchState, MdsError, NetworkPolicy, Request, Step, VirtualFs,
};
use mds_fetch::{Driven, Driver, Fetcher, SetupError};
use mds_runtime::policy::folder_policy;
use mds_runtime::refresh::{Clock, Given, Mark, ValueError, Values};
use mds_runtime::state::LiveFolder;
use mds_runtime::trust::{give, Grant, PersonAtTerminal};

use super::World;

/// A clock that stands until the test turns it.
pub struct Hands {
    wall: Mutex<SystemTime>,
    base: Instant,
    ahead: Mutex<Duration>,
}

impl Hands {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            wall: Mutex::new(UNIX_EPOCH + Duration::from_secs(1_900_000_000)),
            base: Instant::now(),
            ahead: Mutex::new(Duration::ZERO),
        })
    }

    /// Time passes, on both clocks.
    pub fn pass(&self, seconds: u64) {
        let time = Duration::from_secs(seconds);
        *self.wall.lock().unwrap() += time;
        *self.ahead.lock().unwrap() += time;
    }

    /// The clock of the computer is set to another time; no time passes.
    pub fn set_wall(&self, wall: SystemTime) {
        *self.wall.lock().unwrap() = wall;
    }
}

impl Clock for Hands {
    fn wall(&self) -> SystemTime {
        *self.wall.lock().unwrap()
    }

    fn mono(&self) -> Instant {
        self.base + *self.ahead.lock().unwrap()
    }
}

/// A page with the entries `data`, one line each, and `body`.
pub fn page(data: &[String], body: &str) -> String {
    let data: String = data.iter().map(|line| format!("  {line}\n")).collect();
    format!("---\ndata:\n{data}---\n{body}\n")
}

fn files(page: &str) -> VirtualFs {
    VirtualFs::new(HashMap::from([("main.mds".to_owned(), page.to_owned())]))
}

fn step(page: &str, ctx: &FetchContext, state: &FetchState) -> Result<Step, MdsError> {
    compile_step_virtual_fs(
        files(page),
        "main.mds",
        None,
        CompileOptions::default(),
        ctx,
        state,
    )
}

/// The policy of the stored yes, then what `more` adds to it.
type More = Box<dyn Fn(NetworkPolicy) -> NetworkPolicy>;

pub struct Live {
    pub values: Values,
    pub folder: Arc<LiveFolder>,
    pub clock: Arc<Hands>,
    pub mark: Mark,
    pub driver: Driver,
    more: More,
}

impl Live {
    pub fn open(world: &World, name: &str, clock: &Arc<Hands>) -> Self {
        Self::sending(world, name, clock, |policy| Fetcher::new(policy, &[]))
    }

    pub fn sending(
        world: &World,
        name: &str,
        clock: &Arc<Hands>,
        fetcher: impl Fn(Arc<NetworkPolicy>) -> Result<Fetcher, SetupError> + Send + Sync + 'static,
    ) -> Self {
        let folder = Arc::new(world.folder(name));
        let clock = Arc::clone(clock);
        let values = Values::open(Arc::clone(&folder), clock.clone(), fetcher).unwrap();
        let more: More = Box::new(|policy| policy);
        let policy = folder_policy(&Grant::stored(&folder), 1).unwrap();
        let rights = values.permit(Grant::stored(&folder), policy).unwrap();
        Self {
            values,
            folder,
            clock,
            mark: rights.mark,
            driver: rights.driver,
            more,
        }
    }

    /// The host adds `more` to each policy from now on.
    pub fn with_policy(mut self, more: impl Fn(NetworkPolicy) -> NetworkPolicy + 'static) -> Self {
        self.more = Box::new(more);
        self.permit();
        self
    }

    /// A new policy from the yes of now.
    pub fn permit(&mut self) {
        let grant = Grant::stored(&self.folder);
        let policy = (self.more)(folder_policy(&grant, 1).unwrap());
        let rights = self.values.permit(grant, policy).unwrap();
        self.mark = rights.mark;
        self.driver = rights.driver;
    }

    /// Work under the grant of one run for the server at `origin` and what `pages` send.
    /// No file holds it, so a send reads none.
    pub fn run_for(&mut self, origin: &str, pages: &[String]) {
        let records: Vec<_> = pages
            .iter()
            .flat_map(|page| list_sends_virtual_fs(files(page), "main.mds", None).unwrap())
            .collect();
        let item = AllowItem::parse(origin).unwrap();
        let grant = Grant::for_run(&[item], &records).unwrap();
        let policy = folder_policy(&grant, 1).unwrap();
        let rights = self.values.permit(grant, policy).unwrap();
        self.mark = rights.mark;
        self.driver = rights.driver;
    }

    /// Say yes to what `page` sends, then build the policy.
    pub fn allow(&mut self, page: &str) {
        let records = list_sends_virtual_fs(files(page), "main.mds", None).unwrap();
        give(
            &self.folder,
            PersonAtTerminal::stated_by_the_caller(),
            &records,
            &[],
        )
        .unwrap();
        self.permit();
    }

    /// The requests that the compile of `page` needs first.
    pub fn requests(&self, page: &str) -> Vec<Request> {
        match self
            .driver
            .drive_from(&HashMap::new(), |ctx, state| step(page, ctx, state))
            .unwrap()
        {
            Driven::Missing(requests) => requests,
            _ => Vec::new(),
        }
    }

    /// Give the first request of `page`.
    pub fn first(&self, user: &str, page: &str) -> Result<Given, ValueError> {
        let requests = self.requests(page);
        self.values.give(self.mark, user, &requests[..1]).remove(0)
    }

    /// Compile `page` for the user `user` with the values of the folder: its text, or
    /// why it has none.
    pub fn compile(&self, user: &str, page: &str) -> Result<String, String> {
        let mut answers = HashMap::new();
        for _ in 0..8 {
            let driven = self
                .driver
                .drive_from(&answers, |ctx, state| step(page, ctx, state))
                .map_err(|error| error.to_string())?;
            match driven {
                Driven::Done(result) => {
                    self.values
                        .set_uses(self.mark, user, &result.used_requests)
                        .map_err(|error| error.to_string())?;
                    return match result.output {
                        CompiledOutput::Markdown(text) => Ok(text.trim().to_owned()),
                        _ => Err("messages".to_owned()),
                    };
                }
                Driven::Missing(requests) => {
                    let given = self.values.give(self.mark, user, &requests);
                    for (request, given) in requests.iter().zip(given) {
                        let given = given.map_err(|error| error.to_string())?;
                        answers.insert(request.id(), given.response);
                    }
                }
                _ => break,
            }
        }
        Err("too many rounds".to_owned())
    }
}
