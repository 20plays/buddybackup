//! The program that does the work: `bb api`, run as our own child, one JSON object per line.

use gtk::glib;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;

type Answer = Result<Value, String>;

pub struct Backend {
    child: RefCell<Option<(Child, ChildStdin)>>,
    waiting: RefCell<HashMap<u64, async_channel::Sender<Answer>>>,
    next: Cell<u64>,
    lines: async_channel::Sender<(u64, String)>,
    /// Which child we are listening to (answers from an earlier one are ignored).
    generation: Cell<u64>,
}

fn bb() -> PathBuf {
    std::env::var_os("BB_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            let p = std::env::current_exe().ok()?.with_file_name("bb");
            p.is_file().then_some(p)
        })
        .or_else(|| {
            let p = PathBuf::from(std::env::var_os("HOME")?).join(".local/bin/bb");
            p.is_file().then_some(p)
        })
        .unwrap_or_else(|| "bb".into())
}

impl Backend {
    pub fn start() -> Rc<Self> {
        let (tx, rx) = async_channel::unbounded::<(u64, String)>();
        let b = Rc::new(Backend {
            child: RefCell::default(),
            waiting: RefCell::default(),
            next: Cell::new(1),
            lines: tx,
            generation: Cell::new(0),
        });
        b.spawn();
        let me = b.clone();
        glib::spawn_future_local(async move {
            while let Ok((gen, line)) = rx.recv().await {
                if gen != me.generation.get() {
                    continue;
                }
                let v: Value = serde_json::from_str(&line).unwrap_or_default();
                if line.is_empty() || v["event"] == "updated" {
                    // It ended, or was replaced by an update: start the current one.
                    me.stop("Buddybackup restarted; try that again");
                    glib::timeout_future_seconds(1).await;
                    me.spawn();
                } else if let Some(tx) = v["id"]
                    .as_u64()
                    .and_then(|id| me.waiting.borrow_mut().remove(&id))
                {
                    let r = match v["error"].as_str() {
                        Some(e) => Err(e.to_string()),
                        None => Ok(v["result"].clone()),
                    };
                    let _ = tx.try_send(r);
                }
            }
        });
        b
    }

    fn spawn(&self) {
        let gen = self.generation.get() + 1;
        self.generation.set(gen);
        let r = Command::new(bb())
            .arg("api")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn();
        let mut child = match r {
            Ok(c) => c,
            Err(e) => {
                eprintln!("couldn't start {}: {e}", bb().display());
                return;
            }
        };
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        *self.child.borrow_mut() = Some((child, stdin));
        let tx = self.lines.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send_blocking((gen, l)).is_err() {
                    return;
                }
            }
            let _ = tx.send_blocking((gen, String::new())); // it ended
        });
    }

    fn stop(&self, why: &str) {
        self.generation.set(self.generation.get() + 1);
        if let Some((mut c, stdin)) = self.child.borrow_mut().take() {
            drop(stdin); // it stops when this closes
            std::thread::spawn(move || c.wait());
        }
        for (_, tx) in self.waiting.borrow_mut().drain() {
            let _ = tx.try_send(Err(why.into()));
        }
    }

    pub fn shut_down(&self) {
        self.stop("closing");
    }

    async fn ask(&self, mut v: Value) -> Answer {
        let id = self.next.get();
        self.next.set(id + 1);
        v["id"] = json!(id);
        let (tx, rx) = async_channel::bounded(1);
        {
            let mut c = self.child.borrow_mut();
            let Some((_, stdin)) = c.as_mut() else {
                return Err(format!(
                    "couldn't start the program behind this window ({}). Run the install command again",
                    bb().display()
                ));
            };
            self.waiting.borrow_mut().insert(id, tx);
            if writeln!(stdin, "{v}").is_err() {
                self.waiting.borrow_mut().remove(&id);
                return Err("Buddybackup is restarting; try again in a moment".into());
            }
        }
        rx.recv().await.unwrap_or_else(|_| Err("no answer".into()))
    }

    pub async fn overview(&self) -> Answer {
        self.ask(json!({"overview": true})).await
    }

    /// One operation; its text answer.
    pub async fn act(&self, op: Value) -> Result<String, String> {
        let r = self.ask(json!({ "do": op })).await?;
        Ok(r["text"].as_str().unwrap_or("").to_string())
    }
}
