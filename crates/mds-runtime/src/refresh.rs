//! The one way to a new value of a live folder. A first load, a refresh by time and a
//! direct call all ask [`Values`] for one request that a compile under the policy of now
//! has named, and one send answers all who ask for it at one time. A fixed number of
//! threads sends, at most one request at a time to each origin.

use std::cell::{Cell, OnceCell};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use mds::{
    AllowItem, BadAnswer, DeclaredCache, FetchContext, HeaderValue, NetworkPolicy, Origin,
    PolicyError, Request, RequestId, Response, TransportFailure, UsedRequest,
};
use mds_fetch::{run_key, Conditional, Driver, Fetcher, SetupError};

use crate::origin_queue::{
    backoff, retry_after, Health, OriginQueue, Taken, FIRST_WAIT, ORIGINS_AT_ONCE,
};
use crate::state::{LiveFolder, StateError};
use crate::store::{self, Answer, CacheRefused, Full, Keep, Store, Trouble, DEFAULT_LIFETIME};
use crate::text::safe_inline;
use crate::trust::{Grant, OnDisk, SecretsTaken};

mod turns;

pub use crate::store::Fault;

/// The most requests of one folder in each [`WINDOW`].
pub const MAX_REQUESTS: usize = 600;
pub const WINDOW: Duration = Duration::from_secs(10 * 60);
/// The most sends in [`WINDOW`] for values that only answers on demand use.
pub const MAX_DEMAND_SENDS: usize = 200;
/// The longest `etag` that is kept and sent back.
const MAX_ETAG_BYTES: usize = 1024;
/// How long no send goes after the yes could not be read.
const YES_AGAIN: Duration = FIRST_WAIT;

/// The two clocks of the values: the clock of the computer, which counts a sleep, and a
/// clock that never goes back, for the waits.
pub trait Clock: Send + Sync + 'static {
    fn wall(&self) -> SystemTime;
    fn mono(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }

    fn mono(&self) -> Instant {
        Instant::now()
    }
}

/// Why the values of a folder can not start.
#[derive(Debug)]
pub enum StartError {
    State(StateError),
    Sender(SetupError),
    Policy(PolicyError),
    Thread(io::Error),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cause: &dyn fmt::Display = match self {
            Self::State(error) => error,
            Self::Sender(error) => error,
            Self::Policy(error) => error,
            Self::Thread(error) => error,
        };
        write!(f, "the values of this folder can not start: {cause}")
    }
}

impl std::error::Error for StartError {}

/// Which policy a name is from. Each [`Values::permit`] gives a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark(u64);

/// What a compile under one policy uses: the mark of the policy, and a driver that
/// takes each answer from the values with `drive_from`.
pub struct Rights {
    pub mark: Mark,
    pub driver: Driver,
}

/// Why the values give no answer or send nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueError {
    /// The yes or the policy changed after the mark.
    Stale,
    /// The yes can not be read now. Nothing is sent, and nothing is forgotten.
    Unread,
    /// No compile under this policy named the request.
    NotNamed,
    /// The `cache:` of the request is not one of a live page.
    Cache {
        origin: Origin,
        rule: CacheRefused,
    },
    Full(Full),
    /// The origin or the value waits after a fault.
    Wait {
        origin: Origin,
        free_in: Duration,
    },
    /// The folder sent [`MAX_REQUESTS`] requests in [`WINDOW`].
    Window {
        free_in: Option<Duration>,
    },
    /// The answers on demand caused [`MAX_DEMAND_SENDS`] sends in [`WINDOW`].
    AnswersWindow {
        free_in: Duration,
    },
    /// The send gave no answer, and the value has none.
    Fault {
        origin: Origin,
        fault: Fault,
        /// The origin of the target of a redirect that is not followed.
        points_to: Option<Origin>,
    },
    Stopped,
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |origin: &Origin| safe_inline(origin.to_string());
        match self {
            Self::Stale => f.write_str("the yes of this folder changed; compile the page again"),
            Self::Unread => Fault::Unread.fmt(f),
            Self::NotNamed => f.write_str("no page asked for this value"),
            Self::Cache { origin, rule: why } => write!(f, "a value from {}: {why}", shown(origin)),
            Self::Full(full) => full.fmt(f),
            Self::Wait {
                origin,
                free_in: left,
            } => write!(
                f,
                "{} can get the next request in {} s",
                shown(origin),
                left.as_secs()
            ),
            Self::Window { .. } => write!(
                f,
                "this folder sent {MAX_REQUESTS} requests in {} minutes; try again later",
                WINDOW.as_secs() / 60
            ),
            Self::Fault {
                origin,
                fault,
                points_to,
            } => {
                write!(f, "no value from {}: ", shown(origin))?;
                match points_to {
                    Some(target) => write!(
                        f,
                        "the server sends the reader to {}, and a live page does not follow \
                         that. If you trust that address, write the final address in the \
                         template",
                        shown(target)
                    ),
                    None => write!(f, "{fault}"),
                }
            }
            Self::AnswersWindow { free_in: left } => write!(
                f,
                "the answers on demand of this folder sent {MAX_DEMAND_SENDS} requests in {} \
                 minutes; the next one can go in {} s",
                WINDOW.as_secs() / 60,
                left.as_secs()
            ),
            Self::Stopped => f.write_str("the program stops"),
        }
    }
}

impl std::error::Error for ValueError {}

/// How the entries of a page read a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// Each entry takes the envelope: the status, the headers and the body.
    Envelope,
    /// An entry takes the body alone, which no error status has.
    Body,
}

impl Form {
    /// The form of the page whose compile named `request`.
    #[must_use]
    pub fn of(request: &Request) -> Self {
        if request.reads_body_alone() {
            Self::Body
        } else {
            Self::Envelope
        }
    }
}

/// A good answer of the store, as a page shows it. Its `Debug` shows no data.
#[derive(Clone, PartialEq, Eq)]
pub struct Given {
    /// The form of the page that it was given to.
    pub form: Form,
    pub response: Response,
    pub fetched: SystemTime,
    pub checked: SystemTime,
    /// Until when it is good; `None`: it has no end.
    pub end: Option<SystemTime>,
    pub past_end: bool,
    /// Why the last try to make it fresh gave no new answer.
    pub fault: Option<Fault>,
}

impl fmt::Debug for Given {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Given")
            .field("fetched", &self.fetched)
            .field("checked", &self.checked)
            .field("past_end", &self.past_end)
            .field("fault", &self.fault)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The answer is another one now.
    Changed,
    /// The answer is the same.
    Unchanged,
    /// There is no new answer; the old one stays.
    Faulted(Fault),
}

/// What one send did for its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub change: Change,
    pub value: Option<Given>,
}

/// The result of one send, for each who waits for it.
#[derive(Default)]
struct Flight {
    result: Mutex<Option<Result<Outcome, ValueError>>>,
    landed: Condvar,
}

impl Flight {
    fn land(&self, result: Result<Outcome, ValueError>) {
        let mut slot = self.result.lock().unwrap_or_else(PoisonError::into_inner);
        slot.get_or_insert(result);
        self.landed.notify_all();
    }
}

/// A send that runs or waits.
pub struct Pending(Arc<Flight>);

impl Pending {
    /// Wait for the send, which ends with its deadline.
    ///
    /// # Errors
    ///
    /// [`ValueError`] when nothing was sent, or the yes changed meanwhile.
    pub fn wait(&self) -> Result<Outcome, ValueError> {
        let mut slot = self.0.result.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(result) = slot.as_ref() {
                return result.clone();
            }
            slot = self
                .0
                .landed
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// One send in the queue. A job that is dropped frees its waiters.
struct Job {
    id: RequestId,
    mark: Mark,
    request: Request,
    flight: Arc<Flight>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.flight.land(Err(ValueError::Stopped));
    }
}

/// The policy of now, with what judges it and sends under it.
struct Current {
    mark: Mark,
    grant: Grant,
    context: FetchContext,
    fetcher: Fetcher,
}

struct State {
    store: Store,
    current: Option<Arc<Current>>,
    /// The secrets of the grant of the newest policy.
    secrets: Option<SecretsTaken>,
    marks: u64,
    /// The sends in the queue that have not taken their place in the window.
    unplaced: usize,
    /// The requests that a compile under the policy of now named, while a page uses
    /// their value or a send of it runs.
    named: HashMap<RequestId, Request>,
    flights: HashMap<RequestId, Arc<Flight>>,
    queue: OriginQueue<Job>,
    /// When the budget of the folder has room again.
    window_until: Option<Instant>,
    /// The yes could not be read: it is not read for a send before this time.
    unread_until: Option<Instant>,
    /// When each send for an answer on demand of the last [`WINDOW`] went.
    demand_sends: VecDeque<Instant>,
    /// For each value below a redirect that turned, the latest turn. It goes with each
    /// change of the named requests and of the target of a redirect.
    turns: OnceCell<HashMap<RequestId, u64>>,
    /// How often the turns were computed.
    computed: Cell<u64>,
    stopping: bool,
}

struct Shared {
    folder: Arc<LiveFolder>,
    clock: Arc<dyn Clock>,
    /// The budget of the folder: its window of requests.
    budget: Driver,
    state: Mutex<State>,
    changed: Condvar,
    /// Who hears of the end of each send.
    landed: OnceLock<Box<Landed>>,
}

/// What a send brought back.
enum Got {
    Answer(Response, Result<(), BadAnswer>),
    Same {
        etag: Option<Vec<u8>>,
        cache_control: Vec<Vec<u8>>,
    },
}

type Landed = dyn Fn(RequestId, &Result<Outcome, ValueError>) + Send + Sync;

type MakeFetcher = dyn Fn(Arc<NetworkPolicy>) -> Result<Fetcher, SetupError> + Send + Sync;

/// Where the store has an answer that a page showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holding {
    /// In a file.
    File,
    /// In memory only, or nowhere.
    Memory,
    /// A newer answer took its place, so what it was is not known.
    Replaced,
}

/// The values of one live folder. A drop stops it, and waits at most as long as one
/// send may take, [`mds::REQUEST_TIMEOUT`].
pub struct Values {
    shared: Arc<Shared>,
    /// Holds the run key, so a request keeps its ID under each policy.
    base: FetchContext,
    fetcher: Box<MakeFetcher>,
    workers: Vec<JoinHandle<()>>,
}

impl Values {
    /// The values of `folder`, with those of its disk. `fetcher` makes the sender of a
    /// policy.
    ///
    /// # Errors
    ///
    /// [`StartError`].
    pub fn open(
        folder: Arc<LiveFolder>,
        clock: Arc<dyn Clock>,
        fetcher: impl Fn(Arc<NetworkPolicy>) -> Result<Fetcher, SetupError> + Send + Sync + 'static,
    ) -> Result<Self, StartError> {
        let store = Store::open(&folder).map_err(StartError::State)?;
        Self::of_given_store(store, folder, clock, fetcher)
    }

    /// [`Values::open`] with no value of the disk, and none that is written there.
    pub(crate) fn in_memory(
        folder: Arc<LiveFolder>,
        clock: Arc<dyn Clock>,
        fetcher: impl Fn(Arc<NetworkPolicy>) -> Result<Fetcher, SetupError> + Send + Sync + 'static,
    ) -> Result<Self, StartError> {
        Self::of_given_store(Store::in_memory(), folder, clock, fetcher)
    }

    fn of_given_store(
        store: Store,
        folder: Arc<LiveFolder>,
        clock: Arc<dyn Clock>,
        fetcher: impl Fn(Arc<NetworkPolicy>) -> Result<Fetcher, SetupError> + Send + Sync + 'static,
    ) -> Result<Self, StartError> {
        // The core needs one source, and no name below `.invalid` exists.
        let nothing = AllowItem::parse("nothing.invalid")
            .and_then(|item| NetworkPolicy::new(vec![item]))
            .map_err(StartError::Policy)?;
        let base = FetchContext::new(nothing.clone(), run_key().map_err(StartError::Sender)?);
        let sender = fetcher(Arc::new(nothing.clone())).map_err(StartError::Sender)?;
        let mono = Arc::clone(&clock);
        let budget = Driver::new(base.with_policy(nothing), sender)
            .with_window(MAX_REQUESTS, WINDOW)
            .with_clock(move || mono.mono());
        let shared = Arc::new(Shared {
            folder,
            clock,
            budget,
            state: Mutex::new(State {
                store,
                current: None,
                secrets: None,
                marks: 0,
                named: HashMap::new(),
                flights: HashMap::new(),
                queue: OriginQueue::default(),
                window_until: None,
                unread_until: None,
                unplaced: 0,
                demand_sends: VecDeque::new(),
                turns: OnceCell::new(),
                computed: Cell::new(0),
                stopping: false,
            }),
            changed: Condvar::new(),
            landed: OnceLock::new(),
        });
        let mut values = Self {
            shared,
            base,
            fetcher: Box::new(fetcher),
            workers: Vec::with_capacity(ORIGINS_AT_ONCE),
        };
        for _ in 0..ORIGINS_AT_ONCE {
            let shared = Arc::clone(&values.shared);
            let worker = thread::Builder::new()
                .name("mds-values".to_owned())
                .spawn(move || shared.work())
                .map_err(StartError::Thread)?;
            values.workers.push(worker);
        }
        Ok(values)
    }

    pub(crate) fn folder(&self) -> &LiveFolder {
        &self.shared.folder
    }

    /// Take `policy`, which is the one of `grant`, from now on. Each name of the policy
    /// before goes: a compile has to name its requests again.
    ///
    /// # Errors
    ///
    /// [`SetupError`] of the sender.
    pub fn permit(&self, grant: Grant, policy: NetworkPolicy) -> Result<Rights, SetupError> {
        let shared_policy = Arc::new(policy.clone());
        let fetcher = (self.fetcher)(Arc::clone(&shared_policy))?;
        let driver = Driver::new(
            self.base.with_policy(policy.clone()),
            (self.fetcher)(shared_policy)?,
        );
        let mut state = self.shared.held();
        state.marks += 1;
        let mark = Mark(state.marks);
        state.forget();
        // No answer that an old secret opened stays.
        if state.secrets.as_ref() != Some(grant.taken()) {
            state.store.forget_secret_answers();
            state.secrets = Some(grant.taken().clone());
        }
        state.current = Some(Arc::new(Current {
            mark,
            grant,
            context: self.base.with_policy(policy),
            fetcher,
        }));
        Ok(Rights { mark, driver })
    }

    /// The values of `requests`, which a compile of the page `user` under `mark` needs,
    /// in the same order. A stored answer is given with no send, also past its end. The
    /// others are sent, those of different origins at one time. A page that takes the
    /// body alone gets no answer of an error status, but [`ValueError::Fault`].
    pub fn give(
        &self,
        mark: Mark,
        user: &str,
        requests: &[Request],
    ) -> Vec<Result<Given, ValueError>> {
        let asked: Vec<_> = requests
            .iter()
            .map(|request| self.name_request(mark, user, request))
            .collect();
        asked
            .into_iter()
            .zip(requests)
            .map(|(asked, request)| {
                let pending = match asked? {
                    Ok(given) => return Ok(given),
                    Err(pending) => pending,
                };
                let outcome = pending.wait()?;
                match (outcome.value, outcome.change) {
                    (Some(given), _) => self.for_page(request, given),
                    (None, Change::Faulted(fault)) => {
                        Err(self
                            .shared
                            .held()
                            .faulted(request.id(), request.url().origin(), fault))
                    }
                    (None, _) => Err(ValueError::NotNamed),
                }
            })
            .collect()
    }

    /// `given`, an answer of the folder, for the page of `request`.
    fn for_page(&self, request: &Request, given: Given) -> Result<Given, ValueError> {
        let form = Form::of(request);
        let state = self.shared.held();
        match state.refused(request.id(), form, &given.response) {
            Some(fault) => Err(state.faulted(request.id(), request.url().origin(), fault)),
            None => Ok(Given { form, ..given }),
        }
    }

    /// Name `request`, and give its stored answer or the send that gets one.
    fn name_request(
        &self,
        mark: Mark,
        user: &str,
        request: &Request,
    ) -> Result<Result<Given, Pending>, ValueError> {
        let mut state = self.shared.held();
        state.marked(mark)?;
        let lifetime =
            store::lifetime(request.declared_cache()).map_err(|rule| ValueError::Cache {
                origin: request.url().origin(),
                rule,
            })?;
        let id = request.id();
        state
            .store
            .add_use(user, id, lifetime)
            .map_err(ValueError::Full)?;
        state.name(id, request);
        let form = Form::of(request);
        if form == Form::Envelope {
            state.judge_again(id);
        }
        match state.given(id, form, self.shared.clock.wall()) {
            Ok(Some(given)) => Ok(Ok(given)),
            Ok(None) => self.shared.send(&mut state, mark, id).map(Err),
            Err(fault) => Err(state.faulted(id, request.url().origin(), fault)),
        }
    }

    /// [`Values::give`] for one request that waits for nothing: the stored answer, or
    /// the send that gets one, whose end [`Values::on_landed`] tells.
    ///
    /// # Errors
    ///
    /// [`ValueError`]; nothing is sent then. A value with no answer that waits after its
    /// own fault gives that fault.
    pub fn ask(
        &self,
        mark: Mark,
        user: &str,
        request: &Request,
    ) -> Result<Result<Given, Pending>, ValueError> {
        self.name_request(mark, user, request).map_err(|error| {
            let ValueError::Wait { origin, .. } = &error else {
                return error;
            };
            match self.shared.held().store.trouble(request.id()) {
                Some(trouble) if !trouble.fault.not_asked() => ValueError::Fault {
                    origin: origin.clone(),
                    fault: trouble.fault,
                    points_to: trouble.points_to,
                },
                _ => error,
            }
        })
    }

    /// The stored answer of `id` for a page that reads it in `form`, with no send and
    /// no look at the disk.
    ///
    /// # Errors
    ///
    /// [`ValueError::Stale`].
    pub fn peek(&self, mark: Mark, id: RequestId, form: Form) -> Result<Option<Given>, ValueError> {
        let state = self.shared.held();
        state.marked(mark)?;
        state
            .given(id, form, self.shared.clock.wall())
            .map_err(|fault| state.no_answer(id, fault))
    }

    /// The answer of the value `id` that the store has in a file.
    pub(crate) fn answer_on_disk(&self, id: RequestId) -> Option<Response> {
        let state = self.shared.held();
        let answer = state.store.answer_on_disk(id)?;
        Some(answer.response.clone())
    }

    /// Where the store has `response`, an answer of the value `id`.
    pub(crate) fn holding(&self, id: RequestId, response: &Response) -> Holding {
        let state = self.shared.held();
        let newer = state.store.answer(id);
        if newer.is_some_and(|answer| !same(&answer.response, response)) {
            return Holding::Replaced;
        }
        match state.store.answer_on_disk(id) {
            Some(_) => Holding::File,
            None => Holding::Memory,
        }
    }

    /// Whether the policy of `mark` still is the one of now, with no look at the disk.
    pub(crate) fn holds_mark(&self, mark: Mark) -> bool {
        self.shared.held().marked(mark).is_ok()
    }

    /// Call `hook` at the end of each send, with its value. It runs on a thread of the
    /// values and under no lock of them. Only the first hook counts.
    pub fn on_landed(
        &self,
        hook: impl Fn(RequestId, &Result<Outcome, ValueError>) + Send + Sync + 'static,
    ) {
        // A second hook is not taken.
        let _ = self.shared.landed.set(Box::new(hook));
    }

    /// Make the value `id` fresh now, or join the send that does.
    ///
    /// # Errors
    ///
    /// [`ValueError`]; nothing is sent then.
    pub fn start_refresh(&self, mark: Mark, id: RequestId) -> Result<Pending, ValueError> {
        let mut state = self.shared.held();
        state.marked(mark)?;
        self.shared.send(&mut state, mark, id)
    }

    /// [`Values::start_refresh`], then wait.
    ///
    /// # Errors
    ///
    /// [`ValueError`].
    pub fn refresh(&self, mark: Mark, id: RequestId) -> Result<Outcome, ValueError> {
        self.start_refresh(mark, id)?.wait()
    }

    /// The page `user` uses the values of `used`, the list of its last compile, and no
    /// other one.
    ///
    /// # Errors
    ///
    /// [`ValueError`]; the uses then stay as they were.
    pub fn set_uses(&self, mark: Mark, user: &str, used: &[UsedRequest]) -> Result<(), ValueError> {
        let used: Vec<_> = used.iter().map(|used| (used.id, used.cache)).collect();
        self.set_uses_of(mark, user, &used)
    }

    /// [`Values::set_uses`] with the request and the declared `cache` of each value, for
    /// a compile that gives no result.
    ///
    /// # Errors
    ///
    /// [`ValueError`]; the uses then stay as they were.
    pub(crate) fn set_uses_of(
        &self,
        mark: Mark,
        user: &str,
        used: &[(RequestId, DeclaredCache)],
    ) -> Result<(), ValueError> {
        let mut state = self.shared.held();
        state.marked(mark)?;
        let before = state.store.ids_of(user);
        let mut uses = Vec::with_capacity(used.len());
        for &(id, cache) in used {
            let named = state.named.get(&id).ok_or(ValueError::NotNamed)?;
            let lifetime = store::lifetime(cache).map_err(|rule| ValueError::Cache {
                origin: named.url().origin(),
                rule,
            })?;
            uses.push((id, lifetime));
        }
        let result = state.store.set_uses(user, &uses).map_err(ValueError::Full);
        state.forget_unused(&before);
        result
    }

    /// The page `user` is gone.
    pub fn drop_user(&self, user: &str) {
        let mut state = self.shared.held();
        let before = state.store.ids_of(user);
        state.store.drop_user(user);
        state.forget_unused(&before);
    }

    /// How often the turns of the redirects were computed, for the tests.
    #[must_use]
    pub fn turns_computed(&self) -> u64 {
        self.shared.held().computed.get()
    }

    /// How many requests the folder has named.
    #[must_use]
    pub fn named_count(&self) -> usize {
        self.shared.held().named.len()
    }

    /// Each value that a page of the folder named.
    pub(crate) fn named_ids(&self) -> Vec<RequestId> {
        self.shared.held().named.keys().copied().collect()
    }

    /// Whether the values that pages use need more requests than the folder may send.
    pub(crate) fn needs_too_many(&self) -> bool {
        let state = self.shared.held();
        let used = state.named.keys().filter(|id| state.store.used(**id));
        // In thousandths of a request, so that each value counts.
        let needed: u128 = used
            .filter_map(|id| state.store.lifetime_of(*id))
            .filter_map(|lifetime| {
                (WINDOW.as_millis() * 1000).checked_div(ahead(lifetime).as_millis())
            })
            .sum();
        needed > MAX_REQUESTS as u128 * 1000
    }

    /// The values that are due now, and when the next one is. A value that only the
    /// full window keeps back is marked, so that its page says why.
    #[must_use]
    pub fn due(&self) -> Due {
        let mut state = self.shared.held();
        let (wall, mono) = (self.shared.clock.wall(), self.shared.clock.mono());
        let (mut timings, mut kept_back) = (Vec::new(), Vec::new());
        for (&id, request) in &state.named {
            if state.flights.contains_key(&id) {
                continue;
            }
            let wait = state.wait(id, &request.url().origin(), mono);
            let timing = Timing {
                id,
                checked: state.usable(id).map(|answer| answer.checked),
                // An error status with no end is no value for a page that takes the body
                // alone, so such a status gets an end.
                lifetime: state
                    .store
                    .lifetime_of(id)
                    .or_else(|| state.unread_status(id, request).then_some(DEFAULT_LIFETIME)),
                used: state.store.used(id),
                not_before: None,
            };
            if matches!(wait, Some(Waits::Window(_))) {
                kept_back.push(timing);
            }
            timings.push(Timing {
                not_before: wait.and_then(|wait| wall.checked_add(wait.free_in())),
                ..timing
            });
        }
        for id in due(kept_back, wall).now {
            state.hold_back(id, Fault::Window, mono);
        }
        due(timings, wall)
    }

    /// Send nothing more. A send that runs ends with its deadline.
    pub fn stop(&self) {
        let mut state = self.shared.held();
        state.stopping = true;
        drop(state.queue.drain());
        self.shared.changed.notify_all();
    }
}

impl Drop for Values {
    fn drop(&mut self) {
        self.stop();
        for worker in self.workers.drain(..) {
            // A worker that stopped with a fault has freed its waiters already.
            let _ = worker.join();
        }
    }
}

/// Why no send of a value may go now.
enum Waits {
    Window(Duration),
    Unread(Duration),
    Other(Duration),
}

impl Waits {
    fn free_in(&self) -> Duration {
        match *self {
            Self::Window(free_in) | Self::Unread(free_in) | Self::Other(free_in) => free_in,
        }
    }
}

impl State {
    fn forget(&mut self) {
        self.current = None;
        self.named.clear();
        self.turns.take();
        self.flights.clear();
    }

    /// The policy of `mark`, when it is the one of now. No look at the disk.
    fn marked(&self, mark: Mark) -> Result<&Arc<Current>, ValueError> {
        self.current
            .as_ref()
            .filter(|current| current.mark == mark)
            .ok_or(ValueError::Stale)
    }

    /// The folder does not ask for the value `id` now: note why, for its page. The value
    /// keeps all that it has, and the fault of its own while it waits after it.
    fn hold_back(&mut self, id: RequestId, why: Fault, now: Instant) {
        let before = self.store.trouble(id);
        if before
            .as_ref()
            .is_some_and(|t| !t.fault.not_asked() && t.retry_at > now)
        {
            return;
        }
        self.store.set_trouble(
            id,
            Some(Trouble {
                fault: why,
                points_to: None,
                count: before.as_ref().map_or(0, |t| t.count),
                retry_at: before.map_or(now, |t| t.retry_at),
            }),
        );
    }

    /// Keep `request`, which a compile named, as the request of the value `id`.
    fn name(&mut self, id: RequestId, request: &Request) {
        match self.named.entry(id) {
            // The same ID has the same method and address, so no turn changes.
            Entry::Occupied(mut known) => known.get_mut().join(request),
            Entry::Vacant(free) => {
                free.insert(request.clone());
                self.turns.take();
            }
        }
    }

    /// Forget the request of each value of `ids` that no page uses and no send gets: a
    /// free answer in a URL gives a new request each time, and none of them stays.
    fn forget_unused(&mut self, ids: &[RequestId]) {
        for id in ids {
            let unused = !self.store.used(*id) && !self.flights.contains_key(id);
            if unused && self.named.remove(id).is_some() {
                self.turns.take();
            }
        }
    }

    /// The longest of the waits of the value, of its origin and of the folder.
    fn wait(&self, id: RequestId, origin: &Origin, now: Instant) -> Option<Waits> {
        let left = |until: Instant| until.checked_duration_since(now);
        let value = self.store.trouble(id).and_then(|t| left(t.retry_at));
        let other = value.max(self.queue.wait(origin, now));
        let window = self.window_until.and_then(left);
        let unread = self.unread_until.and_then(left);
        if let Some(unread) = unread.filter(|unread| Some(*unread) >= window.max(other)) {
            return Some(Waits::Unread(unread)).filter(|wait| !wait.free_in().is_zero());
        }
        let wait = match (window, other) {
            (Some(window), other) if Some(window) >= other => Waits::Window(window),
            (_, Some(other)) => Waits::Other(other),
            (window, None) => Waits::Window(window?),
        };
        (!wait.free_in().is_zero()).then_some(wait)
    }

    /// The answer of `id` that a page may show. An answer from before a redirect that
    /// leads to it turned to another address is none: a page never shows a mix of an old
    /// and a new chain.
    fn usable(&self, id: RequestId) -> Option<&Answer> {
        let answer = self.store.answer(id)?;
        let turned_above = self.turns().get(&id).copied().unwrap_or(0);
        (answer.order >= turned_above).then_some(answer)
    }

    /// The latest turn above each value, computed at the first look after a change of
    /// the named requests or of the target of a redirect.
    fn turns(&self) -> &HashMap<RequestId, u64> {
        self.turns.get_or_init(|| {
            let turned = |id| {
                self.store
                    .answer(id)
                    .is_some_and(|answer| answer.turned > 0)
            };
            if !self.named.keys().any(|&id| turned(id)) {
                return HashMap::new();
            }
            self.computed.set(self.computed.get() + 1);
            let hops: Vec<_> = self
                .named
                .iter()
                .map(|(&id, request)| {
                    let answer = self.store.answer(id);
                    turns::Hop {
                        id,
                        url: request.url().to_text(),
                        target: answer.and_then(|answer| target(request, &answer.response)),
                        turned: answer.map_or(0, |answer| answer.turned),
                    }
                })
                .collect();
            turns::latest(&hops)
        })
    }

    /// The stored answer of `id` for a page that reads it in `form`. `Err`: the page can
    /// not read its status, which is then the fault of its source.
    fn given(&self, id: RequestId, form: Form, now: SystemTime) -> Result<Option<Given>, Fault> {
        let Some(answer) = self.usable(id) else {
            return Ok(None);
        };
        if let Some(fault) = self.refused(id, form, &answer.response) {
            return Err(fault);
        }
        Ok(Some(Given {
            form,
            response: answer.response.clone(),
            fetched: answer.fetched,
            checked: answer.checked,
            end: self.store.end(id),
            past_end: self.store.past_end(id, now),
            fault: self.store.trouble(id).map(|trouble| trouble.fault),
        }))
    }

    /// Why a page that reads the value `id` in `form` can not have `response`: a body
    /// alone has no error status. A followed redirect is no error. When the folder did
    /// not ask for a new answer, that stays the reason.
    fn refused(&self, id: RequestId, form: Form, response: &Response) -> Option<Fault> {
        let &Response::Http { status, .. } = response else {
            return None;
        };
        let followed = || {
            self.named
                .get(&id)
                .is_some_and(|request| request.redirect_target(response).is_some())
        };
        if form == Form::Envelope || (200..=299).contains(&status) || followed() {
            return None;
        }
        let not_asked = self.store.trouble(id).map(|trouble| trouble.fault);
        Some(
            not_asked
                .filter(|fault| fault.not_asked())
                .unwrap_or(Fault::Answer(BadAnswer::Status(status))),
        )
    }

    /// The error of a page that can not have the stored answer of `id`.
    fn no_answer(&self, id: RequestId, fault: Fault) -> ValueError {
        self.named.get(&id).map_or(ValueError::NotNamed, |request| {
            self.faulted(id, request.url().origin(), fault)
        })
    }

    /// The error of a page that gets no value `id` from `origin` because of `fault`.
    fn faulted(&self, id: RequestId, origin: Origin, fault: Fault) -> ValueError {
        let points_to = self
            .store
            .trouble(id)
            .filter(|trouble| trouble.fault == fault)
            .and_then(|trouble| trouble.points_to);
        ValueError::Fault {
            origin,
            fault,
            points_to,
        }
    }

    /// Whether a page that takes the body alone reads the value `id`, and its stored
    /// answer is one that such a page can not read.
    fn unread_status(&self, id: RequestId, request: &Request) -> bool {
        request.reads_body_alone()
            && self
                .usable(id)
                .is_some_and(|answer| self.refused(id, Form::Body, &answer.response).is_some())
    }

    /// An entry with the envelope reads the value `id` now. A status that was refused
    /// with no such entry is no fault for it, so the value is asked for again.
    fn judge_again(&mut self, id: RequestId) {
        let refused = self.store.trouble(id).is_some_and(|trouble| {
            matches!(trouble.fault, Fault::Answer(BadAnswer::Status(200..=599)))
        });
        if refused {
            self.store.set_trouble(id, None);
        }
    }

    /// The send of `job` is over.
    fn finish_job(&mut self, job: Job, result: Result<Outcome, ValueError>) {
        let ours = self.flights.get(&job.id);
        if ours.is_some_and(|flight| Arc::ptr_eq(flight, &job.flight)) {
            self.flights.remove(&job.id);
        }
        self.store.unpin(job.id);
        self.forget_unused(&[job.id]);
        job.flight.land(result);
    }
}

impl Shared {
    fn held(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tell the hook how the send of `id` ended. The caller holds no lock.
    fn tell(&self, id: RequestId, result: &Result<Outcome, ValueError>) {
        if let Some(hook) = self.landed.get() {
            hook(id, result);
        }
    }

    /// The policy of `mark`, when it is the one of now and the yes on the disk is still
    /// the same. Only a send asks: before it goes, and when its answer is taken in. A yes
    /// that can not be read forgets nothing.
    fn current(&self, state: &mut State, mark: Mark) -> Result<Arc<Current>, ValueError> {
        let current = Arc::clone(state.marked(mark)?);
        match current.grant.look(&self.folder) {
            OnDisk::Same => {
                state.unread_until = None;
                Ok(current)
            }
            OnDisk::Other => {
                state.forget();
                Err(ValueError::Stale)
            }
            OnDisk::Unread => {
                state.unread_until = self.clock.mono().checked_add(YES_AGAIN);
                Err(ValueError::Unread)
            }
        }
    }

    /// Queue a send of the value `id`, or join the one that is there. Each limit is
    /// checked here, before the work.
    fn send(&self, state: &mut State, mark: Mark, id: RequestId) -> Result<Pending, ValueError> {
        let request = state.named.get(&id).ok_or(ValueError::NotNamed)?;
        if let Some(flight) = state.flights.get(&id) {
            return Ok(Pending(Arc::clone(flight)));
        }
        if state.stopping {
            return Err(ValueError::Stopped);
        }
        let origin = request.url().origin();
        let now = self.clock.mono();
        match state.wait(id, &origin, now) {
            Some(Waits::Window(free_in)) => {
                state.hold_back(id, Fault::Window, now);
                return Err(ValueError::Window {
                    free_in: Some(free_in),
                });
            }
            Some(Waits::Unread(_)) => {
                state.hold_back(id, Fault::Unread, now);
                return Err(ValueError::Unread);
            }
            Some(Waits::Other(free_in)) => return Err(ValueError::Wait { origin, free_in }),
            None => {}
        }
        // No more sends than the window has room, those that wait in the queue counted.
        match self.budget.room() {
            Ok(room) if room > state.unplaced => {}
            full => {
                state.hold_back(id, Fault::Window, now);
                let free_in = full.err().and_then(|refused| refused.free_in());
                return Err(self.full_window(state, free_in));
            }
        }
        let request = request.clone();
        let demanded = state.store.only_demanded(id);
        if demanded {
            let now = self.clock.mono();
            // At most `MAX_DEMAND_SENDS` moments are kept.
            while let Some(&first) = state.demand_sends.front() {
                let free_in = (first + WINDOW).saturating_duration_since(now);
                if !free_in.is_zero() {
                    if state.demand_sends.len() >= MAX_DEMAND_SENDS {
                        return Err(ValueError::AnswersWindow { free_in });
                    }
                    break;
                }
                state.demand_sends.pop_front();
            }
        }
        state.store.pin(id).map_err(ValueError::Full)?;
        if state
            .marked(mark)
            .is_ok_and(|current| secret_request(current, &request))
        {
            state.store.mark_secret(id);
        }
        let flight = Arc::new(Flight::default());
        state.flights.insert(id, Arc::clone(&flight));
        let job = Job {
            id,
            mark,
            request,
            flight: Arc::clone(&flight),
        };
        state.queue.push(origin, job);
        state.unplaced += 1;
        if demanded {
            let now = self.clock.mono();
            state.demand_sends.push_back(now);
        }
        self.changed.notify_all();
        Ok(Pending(flight))
    }

    /// One thread of the sends, until the values stop.
    fn work(&self) {
        let mut state = self.held();
        while !state.stopping {
            match state.queue.next_job(self.clock.mono()) {
                Some(Taken::Send(origin, job)) => {
                    drop(state);
                    self.run(&origin, job);
                    state = self.held();
                }
                Some(Taken::Wait(job, free_in)) => {
                    state.unplaced = state.unplaced.saturating_sub(1);
                    let (id, origin) = (job.id, job.request.url().origin());
                    let result = Err(ValueError::Wait { origin, free_in });
                    state.finish_job(job, result.clone());
                    drop(state);
                    self.tell(id, &result);
                    state = self.held();
                }
                None => {
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    /// The window has no room for `free_in`; `None` when the sends in the queue have all
    /// of it.
    fn full_window(&self, state: &mut State, free_in: Option<Duration>) -> ValueError {
        state.window_until = free_in.and_then(|free| self.clock.mono().checked_add(free));
        ValueError::Window { free_in }
    }

    /// The policy to send `job` under, with room in the budget taken.
    fn ready(&self, state: &mut State, job: &Job) -> Result<Arc<Current>, ValueError> {
        state.marked(job.mark)?;
        let now = self.clock.mono();
        // One read for all that are queued, not one for each.
        if state.unread_until.is_some_and(|until| now < until) {
            return Err(ValueError::Unread);
        }
        let current = self.current(state, job.mark)?;
        if let Err(refused) = self.budget.try_reserve(1) {
            return Err(self.full_window(state, refused.free_in()));
        }
        Ok(current)
    }

    fn run(&self, origin: &Origin, job: Job) {
        let mut state = self.held();
        // The job takes its place now, or never.
        state.unplaced = state.unplaced.saturating_sub(1);
        let current = match self.ready(&mut state, &job) {
            Ok(current) => current,
            Err(refused) => {
                let why = match refused {
                    ValueError::Unread => Some(Fault::Unread),
                    ValueError::Window { .. } => Some(Fault::Window),
                    _ => None,
                };
                if let Some(why) = why {
                    state.hold_back(job.id, why, self.clock.mono());
                }
                state
                    .queue
                    .job_done(origin, Health::Neutral, self.clock.mono());
                let (id, result) = (job.id, Err(refused));
                state.finish_job(job, result.clone());
                self.changed.notify_all();
                drop(state);
                self.tell(id, &result);
                return;
            }
        };
        let etag = state.store.answer(job.id).and_then(|a| a.etag.clone());
        drop(state);

        // The check time is the moment before the send, so it is never too late.
        let sent = self.clock.wall();
        let deadline = Instant::now() + mds::REQUEST_TIMEOUT;
        let got = mds::host_panic::catching(AssertUnwindSafe(|| {
            let etag = etag.unwrap_or_default();
            match current
                .fetcher
                .send_conditional(&job.request, &etag, deadline)
            {
                Conditional::Response(response) => {
                    let check = current.context.check_answer(&job.request, &response);
                    Some(Got::Answer(response, check))
                }
                Conditional::NotModified(same) => Some(Got::Same {
                    etag: same.etag().map(<[u8]>::to_vec),
                    cache_control: same.cache_control().to_vec(),
                }),
                // A result that this code does not know is no answer.
                _ => None,
            }
        }))
        .ok()
        .flatten();

        let mut state = self.held();
        // A yes or a policy that went while the send ran takes the answer with it, and a
        // yes that can not be read keeps it out.
        let (health, result) = match self.current(&mut state, job.mark) {
            Ok(current) => {
                let (health, change) = self.take_in(&mut state, &current, &job, sent, got);
                // The answer of the folder: each page has its own form of it.
                let value = state
                    .given(job.id, Form::Envelope, self.clock.wall())
                    .ok()
                    .flatten();
                (health, Ok(Outcome { change, value }))
            }
            Err(refused) => {
                if refused == ValueError::Unread {
                    state.hold_back(job.id, Fault::Unread, self.clock.mono());
                }
                (Health::Neutral, Err(refused))
            }
        };
        state.queue.job_done(origin, health, self.clock.mono());
        let id = job.id;
        state.finish_job(job, result.clone());
        self.changed.notify_all();
        drop(state);
        self.tell(id, &result);
    }

    /// Keep what the send brought, or record why the old answer stays; `None` for a send
    /// that stopped with a fault. Returns what it says about the origin.
    fn take_in(
        &self,
        state: &mut State,
        current: &Current,
        job: &Job,
        sent: SystemTime,
        got: Option<Got>,
    ) -> (Health, Change) {
        let id = job.id;
        // The named request holds what each page reads, also one that came meanwhile.
        let request = state.named.get(&id).unwrap_or(&job.request).clone();
        let got = match got {
            // A page with the envelope can have joined the send, and it reads each status.
            Some(Got::Answer(response, Err(BadAnswer::Status(_)))) => {
                let judged = current.context.check_answer(&request, &response);
                Some(Got::Answer(response, judged))
            }
            got => got,
        };
        let order = state.store.next_order();
        let before = state.store.answer(id).cloned();
        // The origin alone: the path and the query of the target are text of the server.
        let points_to = match &got {
            Some(Got::Answer(response, Err(BadAnswer::Redirect))) => request
                .redirect_target(response)
                .map(|target| target.origin()),
            _ => None,
        };
        let judged = match got {
            None => Err((Fault::Panic, Health::Fault(None))),
            Some(Got::Same {
                etag,
                cache_control,
            }) => match before.clone() {
                Some(mut answer) => {
                    answer.checked = sent;
                    answer.order = order;
                    answer.etag = etag.filter(|e| e.len() <= MAX_ETAG_BYTES).or(answer.etag);
                    let keep = keep(current, &request, &answer.response, &cache_control);
                    Ok((answer, keep, Health::Good))
                }
                // A 304 to a request with no condition.
                None => Err((Fault::Answer(BadAnswer::Status(304)), Health::Neutral)),
            },
            Some(Got::Answer(response, Err(bad))) => {
                Err((Fault::Answer(bad), of_fault(bad, &response, sent)))
            }
            Some(Got::Answer(response, Ok(()))) => {
                let health = asked(&response, sent).map_or(Health::Good, Health::Asked);
                let (response, etag) = kept(response);
                let turned = before.as_ref().map_or(0, |old| {
                    if target(&request, &old.response) == target(&request, &response) {
                        old.turned
                    } else {
                        order
                    }
                });
                let keep = keep(current, &request, &response, &[]);
                let answer = Answer {
                    response,
                    fetched: sent,
                    checked: sent,
                    order,
                    turned,
                    etag,
                };
                Ok((answer, keep, health))
            }
        };
        let judged = judged.and_then(|(answer, keep, health)| {
            let same = before
                .as_ref()
                .is_some_and(|old| same(&old.response, &answer.response));
            let goes_to = |answer: &Answer| target(&request, &answer.response);
            let moved = before.as_ref().and_then(goes_to) != goes_to(&answer);
            match state.store.put(id, answer, keep) {
                Ok(()) => {
                    if moved {
                        state.turns.take();
                    }
                    let change = if same {
                        Change::Unchanged
                    } else {
                        Change::Changed
                    };
                    Ok((health, change))
                }
                Err(full) => Err((Fault::Full(full), Health::Neutral)),
            }
        });
        match judged {
            Ok(done) => {
                state.store.set_trouble(id, None);
                done
            }
            Err((fault, health)) => {
                let count = state.store.trouble(id).map_or(0, |t| t.count);
                let count = count.saturating_add(1);
                let asked = match health {
                    Health::Fault(Some(asked)) | Health::Asked(asked) => asked,
                    _ => Duration::ZERO,
                };
                let now = self.clock.mono();
                let trouble = now
                    .checked_add(backoff(count).max(asked))
                    .map(|retry_at| Trouble {
                        fault,
                        points_to,
                        count,
                        retry_at,
                    });
                state.store.set_trouble(id, trouble);
                (health, Change::Faulted(fault))
            }
        }
    }
}

/// The text of the address that `response` redirects `request` to.
fn target(request: &Request, response: &Response) -> Option<String> {
    request.redirect_target(response).map(|url| url.to_text())
}

/// The time that an error answer asks for. Only a status of a server that is busy or
/// broken counts.
fn asked(response: &Response, now: SystemTime) -> Option<Duration> {
    match response {
        Response::Http {
            status: 408 | 429 | 500..=599,
            headers,
            ..
        } => retry_after(headers, now),
        _ => None,
    }
}

/// What a bad answer says about its origin. An answer that comes whole but can not be
/// used, and a 4xx other than 408 and 429, is the fault of one value. No answer, and a
/// status of a server that is busy or broken, stops the origin for a while.
fn of_fault(bad: BadAnswer, response: &Response, now: SystemTime) -> Health {
    match bad {
        BadAnswer::Status(status @ 400..=499) if status != 408 && status != 429 => Health::Neutral,
        BadAnswer::Body
        | BadAnswer::Redirect
        | BadAnswer::Secret
        | BadAnswer::Transport(
            TransportFailure::BodyTooLarge | TransportFailure::HeadersTooLarge,
        ) => Health::Neutral,
        _ => Health::Fault(asked(response, now)),
    }
}

/// The part of `response` that the values keep, with its `etag`.
fn kept(response: Response) -> (Response, Option<Vec<u8>>) {
    let Response::Http {
        status,
        headers,
        body,
        ..
    } = response
    else {
        return (response, None);
    };
    let etag = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("etag"))
        .map(|(_, value)| value.clone())
        .filter(|etag| etag.len() <= MAX_ETAG_BYTES);
    let headers = headers
        .into_iter()
        .filter(|(name, _)| mds::envelope_keeps_header(name))
        .collect();
    (Response::http(status, headers, body), etag)
}

/// Whether `new` shows what `old` shows. The time of the server is no change.
pub(crate) fn same(old: &Response, new: &Response) -> bool {
    let parts = |response: &Response| match response {
        Response::Http {
            status,
            headers,
            body,
            ..
        } => {
            let headers: Vec<_> = headers
                .iter()
                .filter(|(name, _)| {
                    !name.eq_ignore_ascii_case("date") && !name.eq_ignore_ascii_case("age")
                })
                .cloned()
                .collect();
            Some((*status, headers, body.clone()))
        }
        _ => None,
    };
    parts(old) == parts(new)
}

/// Whether `request` carries a secret, itself or in a value of another entry.
fn secret_request(current: &Current, request: &Request) -> bool {
    request
        .headers()
        .iter()
        .any(|header| matches!(header.value(), HeaderValue::Secret { .. }))
        || current.grant.carries_secret(request.sends())
}

/// Where an answer may be. It stays in memory when the request carries a secret, when
/// the answer holds one, or when the server says `no-store`, now or for the answer
/// that is kept.
fn keep(current: &Current, request: &Request, response: &Response, more: &[Vec<u8>]) -> Keep {
    let Response::Http { headers, body, .. } = response else {
        return Keep::Memory;
    };
    let secret = secret_request(current, request);
    let policy = current.context.policy();
    let holds = policy.holds_secret_value(body)
        || headers
            .iter()
            .any(|(_, value)| policy.holds_secret_value(value));
    let no_store = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("cache-control"))
        .map(|(_, value)| value)
        .chain(more)
        .any(|value| {
            String::from_utf8_lossy(value)
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("no-store"))
        });
    if secret || holds || no_store {
        Keep::Memory
    } else {
        Keep::Disk
    }
}

/// What the time of a refresh depends on, for one value.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub id: RequestId,
    /// The check time of its answer; `None` with no answer.
    pub checked: Option<SystemTime>,
    /// `None`: the value has no end.
    pub lifetime: Option<Duration>,
    /// A page or a waiter uses it.
    pub used: bool,
    /// The end of a wait after a fault.
    pub not_before: Option<SystemTime>,
}

/// The values that are due, and the time of the next one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub now: Vec<RequestId>,
    pub next: Option<SystemTime>,
}

/// How long after its check a value of `lifetime` gets its turn: 80 % of it.
fn ahead(lifetime: Duration) -> Duration {
    lifetime / 5 * 4
}

/// Which of `values` are due at `now`: a used value from 80 % of its lifetime, one
/// with no answer, and one whose check time is after `now`, as after a clock that was
/// set back.
///
/// The value whose turn came first is first, so that each one gets a request also when
/// there are more values than requests. One with no answer or with a check time after
/// `now` goes before the others, and the same turn goes by the ID.
#[must_use]
pub fn due(values: impl IntoIterator<Item = Timing>, now: SystemTime) -> Due {
    let mut turns = Vec::new();
    let mut next: Option<SystemTime> = None;
    for value in values.into_iter().filter(|value| value.used) {
        let (turn, at) = match value.checked {
            Some(checked) if checked <= now => {
                let after = value.lifetime.map(ahead);
                match after.and_then(|after| checked.checked_add(after)) {
                    Some(at) => (at, at),
                    None => continue,
                }
            }
            _ => (SystemTime::UNIX_EPOCH, now),
        };
        // A wait moves the send, not the turn.
        let at = value.not_before.map_or(at, |wait| at.max(wait));
        if at <= now {
            turns.push((turn, value.id));
        } else {
            next = Some(next.map_or(at, |next| next.min(at)));
        }
    }
    turns.sort_unstable();
    Due {
        now: turns.into_iter().map(|(_, id)| id).collect(),
        next,
    }
}
