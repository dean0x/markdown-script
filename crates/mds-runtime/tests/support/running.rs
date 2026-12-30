//! A live folder that runs, as `mds start` runs it: its writer, publisher and state, with
//! the clock and the guard of a test.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mds_fetch::Fetcher;
use mds_runtime::client::AskLimits;
use mds_runtime::folder::{FolderError, Running, Setup};
use mds_runtime::publish::Options;
use mds_runtime::publisher::Permits;
use mds_runtime::read::{read_from, ReadLimits};
use mds_runtime::state::{LiveFolder, Starter};
use mds_runtime::{ReadError, Reading};

use super::git;
use super::live::Hands;
use super::pages::Planted;
use super::site::{Checks, LIMIT};
use super::World;

pub struct Folder {
    pub world: World,
    pub folder: Arc<LiveFolder>,
    pub clock: Arc<Hands>,
    pub checks: Arc<Checks>,
    pub faults: Arc<Planted>,
}

impl Folder {
    /// An empty live folder with its folder of templates.
    pub fn new() -> Self {
        Self::at(World::new(), "notes")
    }

    /// The live folder `name` of `world`.
    pub fn at(world: World, name: &str) -> Self {
        let folder = Arc::new(world.folder(name));
        fs::create_dir_all(folder.path().join("_templates")).unwrap();
        Self {
            world,
            folder,
            clock: Hands::new(),
            checks: Arc::default(),
            faults: Arc::default(),
        }
    }

    /// A live folder `notes` in a new repository.
    pub fn in_repository() -> Self {
        let world = World::new();
        let repo = git::init(world.temp.path(), &world.temp.path().join("repo"));
        fs::create_dir_all(repo.join("notes")).unwrap();
        Self::at(world, "repo/notes")
    }

    pub fn home(&self) -> PathBuf {
        self.world.temp.path().to_owned()
    }

    pub fn path(&self, file: &str) -> PathBuf {
        self.folder.path().join(file)
    }

    pub fn put(&self, file: &str, text: &str) {
        let path = self.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn template(&self, page: &str, text: &str) {
        self.put(&format!("_templates/{page}.mds"), text);
    }

    pub fn read(&self, file: &str) -> Option<String> {
        fs::read_to_string(self.path(file)).ok()
    }

    pub fn exists(&self, file: &str) -> bool {
        fs::symlink_metadata(self.path(file)).is_ok()
    }

    pub fn options(&self) -> Options {
        Options {
            faults: self.faults.clone(),
            git: git::program(&self.home()),
            ..Options::default()
        }
    }

    pub fn setup(&self) -> Setup {
        let mut setup = Setup::new(
            Starter::Window,
            self.checks.clone(),
            Permits::new(),
            Box::new(|policy| Fetcher::new(policy, &[])),
        );
        setup.clock = self.clock.clone();
        setup.writer = self.options();
        setup
    }

    pub fn try_start(&self, setup: Setup) -> Result<Running, FolderError> {
        Running::start_folder(Arc::clone(&self.folder), setup)
    }

    #[track_caller]
    pub fn start_with(&self, setup: Setup) -> Running {
        match self.try_start(setup) {
            Ok(running) => running,
            Err(why) => panic!("the folder does not start: {why}"),
        }
    }

    #[track_caller]
    pub fn start(&self) -> Running {
        self.start_with(self.setup())
    }

    /// Wait until the file `file` holds `part`, and give its text.
    #[track_caller]
    pub fn holds(&self, file: &str, part: &str) -> String {
        let mut last = None;
        until(&format!("{file} never held {part:?}"), || {
            last = self.read(file);
            last.clone().filter(|text| text.contains(part))
        })
    }

    /// Wait until nothing has the name `file`.
    #[track_caller]
    pub fn gone(&self, file: &str) {
        until(&format!("{file} stays"), || {
            (!self.exists(file)).then_some(())
        });
    }
}

/// Ask `found` again and again, at most [`LIMIT`].
#[track_caller]
pub fn until<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + LIMIT;
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(Instant::now() < end, "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The variables of the test: its own base, and never that of the user.
pub fn variables(world: &World) -> impl FnMut(&str) -> Option<OsString> {
    let base: OsString = world.temp.path().join("base").into();
    move |name| matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA").then(|| base.clone())
}

/// The page that the program of the folder gives.
// The error of a read is large by its fields; a test returns it as it is.
#[allow(clippy::result_large_err)]
#[track_caller]
pub fn from_program(
    live: &Folder,
    file: &str,
    answers: &[(&str, &str)],
) -> Result<Reading, ReadError> {
    let limits = ReadLimits {
        first_text: LIMIT,
        ask: AskLimits::default(),
    };
    let path = live.path(file);
    read_from(
        variables(&live.world),
        &*live.clock,
        &path,
        answers,
        &limits,
    )
}
