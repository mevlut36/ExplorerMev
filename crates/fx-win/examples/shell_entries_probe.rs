//! Sonde : quelles entrées d'extensions le menu contextuel propose-t-il ? Peut en exécuter une.
//! Usage : shell_entries_probe <chemin> [fond] [exec <texte du libellé>]
//!   « fond » : menu du fond du dossier <chemin> ; « exec » : exécute la première entrée dont le
//!   libellé contient le texte.
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first().cloned() else {
        println!("usage : shell_entries_probe <chemin> [fond] [exec <libellé>]");
        return;
    };
    let background = args.iter().any(|a| a == "fond");
    let exec = args
        .iter()
        .position(|a| a == "exec")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let t = Instant::now();
    println!(
        "commandes de paquets enregistrées : {}",
        fx_win::modern_verbs::registered().len()
    );
    println!("  (lecture des manifestes : {:?})", t.elapsed());
    let host = match fx_win::shell_host::ShellHost::start("sonde") {
        Ok(h) => h,
        Err(e) => {
            println!("hôte Shell indisponible : {e}");
            return;
        }
    };
    let (tx, rx) = channel();
    let p = PathBuf::from(&path);
    let t = Instant::now();
    let wanted = exec.clone();
    assert!(host.post(move |ctx| {
        let (folder, items) = if background {
            (p.clone(), Vec::new())
        } else {
            (p.parent().map(PathBuf::from).unwrap_or_default(), vec![p.clone()])
        };
        let entries = fx_win::shell_entries::prepare(ctx, &folder, &items);
        let outcome = wanted.as_deref().map(|w| {
            match entries
                .iter()
                .flat_map(|e| std::iter::once(e).chain(e.children.iter()))
                .find(|e| e.children.is_empty() && e.label.to_lowercase().contains(&w.to_lowercase()))
            {
                Some(e) => format!(
                    "« {} » : {:?}",
                    e.label,
                    fx_win::shell_entries::invoke(e.index, 0, 0, 0)
                ),
                None => format!("aucune entrée ne contient « {w} »"),
            }
        });
        let _ = tx.send((entries, outcome));
    }));
    let Ok((entries, outcome)) = rx.recv_timeout(Duration::from_secs(30)) else {
        println!("aucune réponse en 30 s");
        return;
    };
    println!("{} entrées en {:?}", entries.len(), t.elapsed());
    for e in &entries {
        let icon = e
            .icon
            .as_ref()
            .map(|i| format!("{}x{}", i.width, i.height))
            .unwrap_or("—".into());
        println!(
            "  [{}] {} (icône {}) verbe={} moderne={}",
            e.index, e.label, icon, e.verb, e.modern
        );
        for c in &e.children {
            let icon = c
                .icon
                .as_ref()
                .map(|i| format!("{}x{}", i.width, i.height))
                .unwrap_or("—".into());
            println!(
                "        [{}] {} (icône {}) verbe={}",
                c.index, c.label, icon, c.verb
            );
        }
    }
    if let Some(o) = outcome {
        println!("exécution : {o}");
        // Laisse au programme lancé le temps de démarrer avant de quitter la sonde.
        std::thread::sleep(Duration::from_secs(3));
    }
}
