//! Journal d'annulation (Ctrl+Z) et de rétablissement (Ctrl+R, Ctrl+Y, Ctrl+Maj+Z) des
//! opérations sur les fichiers : renommage, suppression vers la corbeille, déplacement, copie,
//! création. Commun à tous les onglets et volets, comme dans l'Explorateur.
//!
//! Chaque opération terminée fournit son inverse ([`fx_win::fileop::OpOutcome::undo`]) ;
//! exécuter un inverse fournit à son tour l'inverse de l'inverse, qui passe dans l'autre pile.

use fx_win::fileop::FileOp;

/// Nombre maximal d'opérations mémorisées dans chaque pile.
const MAX_ENTRIES: usize = 100;

/// Provenance d'une opération sur les fichiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// Demandée par l'utilisateur : devient annulable.
    User,
    /// Annulation d'une opération du journal : devient rétablissable.
    Undo,
    /// Rétablissement d'une opération annulée : redevient annulable.
    Redo,
}

/// Une opération du journal : son libellé (« Renommage »…) et l'opération à exécuter.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub what: String,
    pub op: FileOp,
    /// Échecs déjà rencontrés en essayant de l'exécuter.
    failures: u8,
}

/// Au bout de ce nombre d'échecs, une entrée est abandonnée : elle bloquerait les précédentes.
const MAX_FAILURES: u8 = 2;

/// Sort de ce qui n'a pas pu être annulé ou rétabli.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rest {
    /// Tout a été fait, ou rien ne peut être retenté.
    Nothing,
    /// Remis dans la pile : la même commande réessaie.
    Kept,
    /// Abandonné après plusieurs échecs.
    Dropped,
}

/// Fin d'une annulation ou d'un rétablissement.
#[derive(Default)]
pub(crate) struct Finished {
    /// Opération qui défait ce qui vient d'être fait.
    pub inverse: Option<FileOp>,
    /// Ce qui n'a pas été fait.
    pub remaining: Option<FileOp>,
    pub failed: bool,
}

/// Entrée en cours d'exécution.
struct Running {
    failures: u8,
    /// Place de l'entrée dans sa pile : ce qui n'a pas été fait y retourne, sous les opérations
    /// terminées entre-temps.
    at: usize,
}

/// Résultat d'une demande d'annulation ou de rétablissement.
pub(crate) enum Take {
    Run(Entry),
    /// Rien à annuler ou à rétablir.
    Empty,
    /// Une annulation ou un rétablissement est déjà en cours.
    Busy,
}

#[derive(Default)]
pub(crate) struct Journal {
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    running: Option<Running>,
}

fn push(stack: &mut Vec<Entry>, entry: Entry) {
    if stack.len() >= MAX_ENTRIES {
        stack.remove(0);
    }
    stack.push(entry);
}

impl Journal {
    /// Une opération de l'utilisateur vient d'aboutir : elle devient annulable et ce qui avait
    /// été annulé ne peut plus être rétabli.
    pub(crate) fn record(&mut self, what: String, undo: FileOp) {
        self.redo.clear();
        push(
            &mut self.undo,
            Entry {
                what,
                op: undo,
                failures: 0,
            },
        );
    }

    /// Prochaine opération à exécuter pour annuler (`Origin::Undo`) ou rétablir
    /// (`Origin::Redo`). Une seule à la fois : l'ordre des opérations compte.
    pub(crate) fn take(&mut self, origin: Origin) -> Take {
        if self.running.is_some() {
            return Take::Busy;
        }
        let stack = match origin {
            Origin::Undo => &mut self.undo,
            Origin::Redo => &mut self.redo,
            Origin::User => return Take::Empty,
        };
        match stack.pop() {
            Some(e) => {
                self.running = Some(Running {
                    failures: e.failures,
                    at: stack.len(),
                });
                Take::Run(e)
            }
            None => Take::Empty,
        }
    }

    /// Fin d'une annulation ou d'un rétablissement : son inverse (s'il y en a un) passe dans
    /// l'autre pile, et ce qui n'a pas été fait revient dans la sienne.
    pub(crate) fn finish(&mut self, origin: Origin, what: &str, end: Finished) -> Rest {
        let Some(running) = self.running.take() else {
            return Rest::Nothing;
        };
        let (own, other) = match origin {
            Origin::Undo => (&mut self.undo, &mut self.redo),
            Origin::Redo => (&mut self.redo, &mut self.undo),
            Origin::User => return Rest::Nothing,
        };
        if let Some(op) = end.inverse {
            push(
                other,
                Entry {
                    what: what.to_owned(),
                    op,
                    failures: 0,
                },
            );
        }
        let Some(op) = end.remaining else {
            return Rest::Nothing;
        };
        let failures = running.failures + u8::from(end.failed);
        if failures >= MAX_FAILURES {
            return Rest::Dropped;
        }
        own.insert(
            running.at.min(own.len()),
            Entry {
                what: what.to_owned(),
                op,
                failures,
            },
        );
        Rest::Kept
    }

    /// Libellé de la prochaine opération à annuler ou à rétablir.
    pub(crate) fn next_label(&self, origin: Origin) -> Option<&str> {
        let stack = match origin {
            Origin::Undo => &self.undo,
            Origin::Redo => &self.redo,
            Origin::User => return None,
        };
        stack.last().map(|e| e.what.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn op(name: &str) -> FileOp {
        FileOp::Rename {
            item: PathBuf::from(name),
            new_name: OsString::from(name),
        }
    }

    fn done(inverse: &str) -> Finished {
        Finished {
            inverse: Some(op(inverse)),
            ..Finished::default()
        }
    }

    fn label(t: Take) -> Option<String> {
        match t {
            Take::Run(e) => Some(e.what),
            _ => None,
        }
    }

    #[test]
    fn undo_then_redo_then_new_op_clears_redo() {
        let mut j = Journal::default();
        j.record("a".into(), op("a"));
        j.record("b".into(), op("b"));
        assert_eq!(j.next_label(Origin::Undo), Some("b"));

        let e = match j.take(Origin::Undo) {
            Take::Run(e) => e,
            _ => panic!("annulation attendue"),
        };
        assert!(matches!(j.take(Origin::Undo), Take::Busy), "une seule à la fois");
        j.finish(Origin::Undo, &e.what, done("b2"));
        assert_eq!(j.next_label(Origin::Redo), Some("b"));

        assert_eq!(label(j.take(Origin::Redo)).as_deref(), Some("b"));
        j.finish(Origin::Redo, "b", done("b3"));
        assert_eq!(j.next_label(Origin::Undo), Some("b"));
        assert!(matches!(j.take(Origin::Redo), Take::Empty));

        // Annuler puis faire une nouvelle opération : plus rien à rétablir.
        assert!(label(j.take(Origin::Undo)).is_some());
        j.finish(Origin::Undo, "b", done("b4"));
        j.record("c".into(), op("c"));
        assert!(j.next_label(Origin::Redo).is_none());
    }

    #[test]
    fn failed_undo_releases_the_journal() {
        let mut j = Journal::default();
        j.record("a".into(), op("a"));
        assert!(label(j.take(Origin::Undo)).is_some());
        let end = Finished {
            failed: true,
            ..Finished::default()
        };
        assert_eq!(j.finish(Origin::Undo, "a", end), Rest::Nothing);
        assert!(matches!(j.take(Origin::Undo), Take::Empty));
        assert!(j.next_label(Origin::Redo).is_none());
    }

    #[test]
    fn what_was_not_undone_stays_until_it_fails_twice() {
        let mut j = Journal::default();
        j.record("ancien".into(), op("x"));
        j.record("b".into(), op("b"));
        let failed = || Finished {
            remaining: Some(op("b")),
            failed: true,
            ..Finished::default()
        };
        assert_eq!(label(j.take(Origin::Undo)).as_deref(), Some("b"));
        assert_eq!(j.finish(Origin::Undo, "b", failed()), Rest::Kept);
        // Un arrêt par l'utilisateur ne compte pas comme un échec.
        assert_eq!(
            label(j.take(Origin::Undo)).as_deref(),
            Some("b"),
            "pas l'opération d'avant"
        );
        let stopped = Finished {
            inverse: Some(op("b1")),
            remaining: Some(op("b2")),
            failed: false,
        };
        assert_eq!(j.finish(Origin::Undo, "b", stopped), Rest::Kept);
        assert_eq!(
            j.next_label(Origin::Redo),
            Some("b"),
            "la partie faite est rétablissable"
        );
        assert_eq!(label(j.take(Origin::Undo)).as_deref(), Some("b"));
        assert_eq!(j.finish(Origin::Undo, "b", failed()), Rest::Dropped);
        assert_eq!(j.next_label(Origin::Undo), Some("ancien"));
    }

    #[test]
    fn what_was_not_undone_goes_below_newer_operations() {
        let mut j = Journal::default();
        j.record("a".into(), op("a"));
        assert!(label(j.take(Origin::Undo)).is_some());
        j.record("nouvelle".into(), op("n"));
        let end = Finished {
            remaining: Some(op("a")),
            ..Finished::default()
        };
        assert_eq!(j.finish(Origin::Undo, "a", end), Rest::Kept);
        assert_eq!(j.next_label(Origin::Undo), Some("nouvelle"));
    }

    #[test]
    fn bounded() {
        let mut j = Journal::default();
        for i in 0..MAX_ENTRIES + 10 {
            j.record(i.to_string(), op("x"));
        }
        assert_eq!(j.undo.len(), MAX_ENTRIES);
    }
}
