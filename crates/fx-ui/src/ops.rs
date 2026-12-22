//! Exécution des opérations sur les fichiers : chacune sur son propre thread OLE (STA), car
//! `IFileOperation` peut durer et afficher des dialogues. Le thread d'interface n'attend jamais.

use std::path::{Path, PathBuf};
use std::time::Duration;

use fx_win::dragdrop::DropCompletion;
use fx_win::fileop::{FileOp, OpOptions, OpOutcome, Source, copy_or_move, perform};

/// Temps laissé à Windows pour refermer un dossier dont la surveillance vient d'être arrêtée.
pub const RELEASE_DELAY: Duration = Duration::from_millis(100);

/// Ce qu'il faut faire.
pub enum Job {
    Op(FileOp),
    Paste {
        dest: PathBuf,
    },
    Drop {
        items: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
        /// Dépôt reçu d'un glisser-déposer : la source est prévenue à la fin de l'opération.
        completion: Option<DropCompletion>,
    },
}

impl Job {
    /// Éléments que l'opération déplace, renomme ou supprime. Windows refuse de déplacer un
    /// dossier dont un sous-dossier est ouvert : l'appelant suspend d'abord leur surveillance.
    /// Vide pour un collage : voir `suspend` dans [`spawn`].
    pub fn moved_items(&self) -> Vec<&Path> {
        match self {
            Job::Op(op) => op.moved_items(),
            Job::Drop {
                items, is_move: true, ..
            } => items.iter().map(PathBuf::as_path).collect(),
            Job::Drop { .. } | Job::Paste { .. } => Vec::new(),
        }
    }
}

/// Fin d'une opération.
pub struct Report {
    pub result: Result<OpOutcome, String>,
    /// Ce qui reste à faire si l'opération a échoué, a été arrêtée ou n'est que partielle.
    pub remaining: Option<FileOp>,
}

/// Appelle `done` exactement une fois, même si le thread ne démarre pas ou s'arrête en route : le
/// journal d'annulation et la fermeture de la fenêtre attendent cette réponse.
struct Done<F: FnOnce(Report)>(Option<F>);

impl<F: FnOnce(Report)> Done<F> {
    fn call(mut self, report: Report) {
        if let Some(f) = self.0.take() {
            f(report);
        }
    }
}

impl<F: FnOnce(Report)> Drop for Done<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(Report {
                result: Err("l'opération n'a pas pu démarrer".into()),
                remaining: None,
            });
        }
    }
}

/// Lance `job` après `delay` ; `done` est appelé une fois, en général depuis le thread de
/// l'opération. `suspend` reçoit les éléments qu'un collage va déplacer (lire le presse-papiers
/// peut être long : jamais sur le thread d'interface) et indique si une surveillance a été arrêtée.
pub fn spawn(
    job: Job,
    owner: isize,
    delay: Duration,
    suspend: impl FnOnce(Vec<PathBuf>) -> bool + Send + 'static,
    done: impl FnOnce(Report) + Send + 'static,
) {
    let done = Done(Some(done));
    let spawned = std::thread::Builder::new()
        .name("fx-fileop".into())
        .spawn(move || {
            let mut job = job;
            let _ole = match fx_win::com::OleApartment::init() {
                Ok(o) => o,
                Err(e) => {
                    done.call(Report {
                        result: Err(format!("initialisation OLE impossible : {e}")),
                        remaining: None,
                    });
                    return;
                }
            };
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            if matches!(job, Job::Paste { .. }) {
                let cut = fx_win::clipboard::cut_items();
                if !cut.is_empty() && suspend(cut) {
                    std::thread::sleep(RELEASE_DELAY);
                }
            }
            let opts = OpOptions { owner, silent: false };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &job {
                Job::Op(op) => perform(op, opts),
                Job::Paste { dest } => fx_win::clipboard::paste(dest, opts).map(Option::unwrap_or_default),
                Job::Drop {
                    items, dest, is_move, ..
                } => copy_or_move(Source::Paths(items), dest, *is_move, opts),
            }));
            let result = match result {
                Ok(Ok(out)) => Ok(out),
                Ok(Err(e)) => Err(e.message()),
                Err(_) => Err("erreur interne pendant l'opération".into()),
            };
            if let Job::Drop { completion, .. } = &mut job
                && let Some(c) = completion.take()
            {
                c.finish(result.as_ref().is_ok_and(|o| !o.aborted));
            }
            let partial = result.as_ref().map_or(true, |o| o.aborted || o.note.is_some());
            let remaining = match &job {
                Job::Op(op) if partial => op.remaining(),
                _ => None,
            };
            done.call(Report { result, remaining });
        });
    if let Err(e) = spawned {
        // La fermeture du thread a été détruite, donc `done` appelé.
        tracing::error!("thread d'opération non démarré : {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_is_called_once_even_if_the_job_is_dropped() {
        let calls = std::cell::Cell::new(0);
        drop(Done(Some(|r: Report| {
            assert!(r.result.is_err());
            calls.set(calls.get() + 1);
        })));
        assert_eq!(calls.get(), 1);
        Done(Some(|_: Report| calls.set(calls.get() + 1))).call(Report {
            result: Ok(OpOutcome::default()),
            remaining: None,
        });
        assert_eq!(calls.get(), 2);
    }
}
