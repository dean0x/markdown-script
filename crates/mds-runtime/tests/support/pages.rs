//! A live folder with the writer of its files, and faults that a test plants.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mds_runtime::publish::{Fault, Faults, Options, Point, Writer};
use mds_runtime::publisher::{PageSpec, PageWriter, WriteRefused};
use mds_runtime::state::LiveFolder;

use super::World;

/// The text of a page of `template` with the body `body`.
pub fn text(template: &str, body: &str) -> String {
    format!("{body}\n\n<!-- live page, made by mds start from _templates/{template}.mds -->\n")
}

/// The text of the page `node`.
pub fn node(body: &str) -> String {
    text("node", body)
}

/// Each planted fault acts one time.
#[derive(Default)]
pub struct Planted(Mutex<Vec<(Point, String, Fault)>>);

impl Planted {
    pub fn plant(&self, point: Point, page: &str, fault: Fault) {
        self.0.lock().unwrap().push((point, page.to_owned(), fault));
    }

    pub fn left(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

impl Faults for Planted {
    fn at(&self, point: Point, page: &str) -> Option<Fault> {
        let mut planted = self.0.lock().unwrap();
        let at = planted
            .iter()
            .position(|(p, name, _)| *p == point && name == page)?;
        Some(planted.remove(at).2)
    }
}

pub struct Pages {
    pub world: World,
    pub folder: Arc<LiveFolder>,
    pub faults: Arc<Planted>,
}

impl Pages {
    pub fn new() -> Self {
        let world = World::new();
        let folder = Arc::new(world.folder("notes"));
        Self {
            world,
            folder,
            faults: Arc::default(),
        }
    }

    pub fn options(&self) -> Options {
        Options {
            faults: self.faults.clone(),
            ..Options::default()
        }
    }

    /// The writer of a program that starts now.
    pub fn writer(&self) -> Writer {
        Writer::open(Arc::clone(&self.folder), self.options()).unwrap()
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.folder.path().join(rel)
    }

    pub fn file(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap()
    }

    /// A person writes `text`, also over a page that is read-only.
    pub fn edit(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        if path.exists() {
            fs::remove_file(&path).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    /// The private files of the folder `name` of the state of this live folder.
    pub fn state_files(&self, name: &str) -> Vec<PathBuf> {
        let files = self.world.state_files().into_iter();
        files
            .filter(|file| file.parent().is_some_and(|folder| folder.ends_with(name)))
            .collect()
    }

    /// The records, each as JSON.
    pub fn records(&self) -> Vec<serde_json::Value> {
        let files = self.state_files("pages").into_iter();
        files
            .map(|file| serde_json::from_slice(&fs::read(file).unwrap()).unwrap())
            .collect()
    }

    /// The texts of the kept edits, in the order of their files.
    pub fn kept(&self) -> Vec<String> {
        let files = self.state_files("edits").into_iter();
        files
            .filter(|file| file.extension().is_some_and(|ext| ext == "md"))
            .map(|file| fs::read_to_string(file).unwrap())
            .collect()
    }
}

/// The reason of a write that the writer refused.
pub fn why(result: Result<(), WriteRefused>) -> String {
    match result {
        Err(WriteRefused::Failed(why)) => why,
        other => panic!("the writer does not refuse it: {other:?}"),
    }
}

pub fn put(writer: &dyn PageWriter, page: &str, text: &str) {
    if let Err(refused) = writer.write(page, text) {
        panic!("the page {page} was refused: {refused:?}");
    }
}

pub fn spec(name: &str, template: &str) -> PageSpec {
    PageSpec {
        name: name.to_owned(),
        template: format!("_templates/{template}.mds"),
    }
}
