//! Sonde : que renvoie la surveillance sur un chemin WSL ? (comptes seulement)
//! Usage : wsl_watch_probe <chemin> [secondes]
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        println!("usage : wsl_watch_probe <chemin> [secondes]");
        return;
    };
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(3);
    let log = Arc::new(Mutex::new(Vec::<(Duration, String)>::new()));
    let start = Instant::now();
    let l2 = log.clone();
    let w = fx_win::watcher::watch(Path::new(&path), move |batch| {
        let summary = format!(
            "{} événements, dont {} overflow, {} gone",
            batch.len(),
            batch
                .iter()
                .filter(|c| matches!(c, fx_win::watcher::DirChange::Overflow))
                .count(),
            batch
                .iter()
                .filter(|c| matches!(c, fx_win::watcher::DirChange::Gone))
                .count()
        );
        if let Ok(mut l) = l2.lock() {
            l.push((start.elapsed(), summary));
        }
    });
    match w {
        Ok(_w) => std::thread::sleep(Duration::from_secs(secs)),
        Err(e) => println!("surveillance impossible : {e:?}"),
    }
    let l = log.lock().map(|l| l.clone()).unwrap_or_default();
    println!("{} lots en {secs} s", l.len());
    for (t, s) in l.iter().take(8) {
        println!("  +{t:?} : {s}");
    }
}
