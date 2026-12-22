//! Surveillance d'un partage WSL : le système de fichiers ne gère pas les notifications de
//! changement (`ERROR_INVALID_FUNCTION`). Elle doit rester silencieuse : un événement « Gone »
//! faisait recharger le dossier en boucle (interface bloquée sur « Chargement… »).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[test]
fn watching_a_wsl_share_never_reports_the_folder_as_gone() {
    let Some(distro) = fx_win::wsl::distributions().into_iter().next() else {
        println!("aucune distribution WSL installée : test ignoré");
        return;
    };
    let path = PathBuf::from(format!(r"\\wsl.localhost\{distro}"));
    let batches = Arc::new(Mutex::new(Vec::new()));
    let b2 = batches.clone();
    let watcher = fx_win::watcher::watch(&path, move |batch| {
        if let Ok(mut b) = b2.lock() {
            b.push(batch);
        }
    });
    // Soit la surveillance est refusée d'emblée, soit elle démarre : jamais de « Gone ».
    if let Ok(_w) = watcher {
        std::thread::sleep(Duration::from_millis(600));
    }
    let got = batches.lock().map(|b| b.clone()).unwrap_or_default();
    assert!(
        !got.iter()
            .flatten()
            .any(|c| matches!(c, fx_win::watcher::DirChange::Gone)),
        "{got:?}"
    );
}
