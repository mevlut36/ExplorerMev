//! `IFileOperation` sur des fichiers réels (mode silencieux, dossier temporaire).
//! La corbeille n'est utilisée que par des tests qui restaurent ce qu'ils y mettent.

use std::ffi::OsString;

use fx_win::com::ComApartment;
use fx_win::fileop::{FileOp, OpOptions, perform};

type Res = Result<(), Box<dyn std::error::Error>>;

const SILENT: OpOptions = OpOptions {
    owner: 0,
    silent: true,
};

#[test]
fn rename_new_folder_copy_move_delete() -> Res {
    let _com = ComApartment::sta()?;
    let dir = tempfile::tempdir()?;
    let a = dir.path().join("a.txt");
    std::fs::write(&a, b"contenu")?;

    // Renommer.
    let out = perform(
        &FileOp::Rename {
            item: a.clone(),
            new_name: OsString::from("b.txt"),
        },
        SILENT,
    )?;
    let b = dir.path().join("b.txt");
    assert!(b.exists() && !a.exists());
    assert_eq!(out.created.len(), 1);

    // Nouveau dossier, deux fois : la collision donne « (2) ».
    let nf = |name: &str| FileOp::NewFolder {
        parent: dir.path().to_path_buf(),
        name: OsString::from(name),
    };
    let first = perform(&nf("Nouveau dossier"), SILENT)?;
    let second = perform(&nf("Nouveau dossier"), SILENT)?;
    assert!(dir.path().join("Nouveau dossier").is_dir());
    assert_eq!(first.created.len(), 1);
    assert_eq!(second.created.len(), 1);
    assert_ne!(
        first.created[0], second.created[0],
        "le second dossier doit être renommé"
    );
    assert!(second.created[0].is_dir());

    // Copier sur place : copie renommée, pas de conflit.
    let copy = perform(
        &FileOp::Copy {
            items: vec![b.clone()],
            dest: dir.path().to_path_buf(),
        },
        SILENT,
    )?;
    assert_eq!(copy.created.len(), 1);
    assert_ne!(copy.created[0], b);
    assert_eq!(std::fs::read(&copy.created[0])?, b"contenu");

    // Déplacer dans le nouveau dossier.
    let target = dir.path().join("Nouveau dossier");
    perform(
        &FileOp::Move {
            items: vec![b.clone()],
            dest: target.clone(),
        },
        SILENT,
    )?;
    assert!(!b.exists() && target.join("b.txt").exists());

    // Suppression définitive.
    perform(
        &FileOp::Delete {
            items: vec![target.clone()],
            permanent: true,
        },
        SILENT,
    )?;
    assert!(!target.exists());
    Ok(())
}

#[test]
fn unicode_names_survive_operations() -> Res {
    let _com = ComApartment::sta()?;
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("été 😀.txt");
    std::fs::write(&src, b"x")?;
    perform(
        &FileOp::Rename {
            item: src,
            new_name: OsString::from("évolution 日本.txt"),
        },
        SILENT,
    )?;
    assert!(dir.path().join("évolution 日本.txt").exists());
    Ok(())
}

/// Exécute l'inverse de `out` et renvoie le résultat (dont l'inverse de l'inverse).
fn undo(out: &fx_win::fileop::OpOutcome) -> Result<fx_win::fileop::OpOutcome, Box<dyn std::error::Error>> {
    let op = out.undo.as_ref().ok_or("aucune opération inverse")?;
    Ok(perform(op, SILENT)?)
}

#[test]
fn undo_redo_rename_and_move() -> Res {
    let _com = ComApartment::sta()?;
    let dir = tempfile::tempdir()?;
    let a = dir.path().join("a.txt");
    std::fs::write(&a, b"x")?;
    let b = dir.path().join("b.txt");

    let out = perform(
        &FileOp::Rename {
            item: a.clone(),
            new_name: OsString::from("b.txt"),
        },
        SILENT,
    )?;
    assert!(b.exists());
    let undone = undo(&out)?;
    assert!(a.exists() && !b.exists(), "annuler le renommage");
    undo(&undone)?;
    assert!(b.exists() && !a.exists(), "rétablir le renommage");

    // Déplacement d'un dossier (avec contenu) et d'un fichier.
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub)?;
    std::fs::write(sub.join("inner.txt"), b"y")?;
    let target = dir.path().join("target");
    std::fs::create_dir(&target)?;
    let out = perform(
        &FileOp::Move {
            items: vec![b.clone(), sub.clone()],
            dest: target.clone(),
        },
        SILENT,
    )?;
    assert!(target.join("b.txt").exists() && target.join("sub").join("inner.txt").exists());
    let undone = undo(&out)?;
    assert!(
        b.exists() && sub.join("inner.txt").exists(),
        "annuler le déplacement"
    );
    assert!(!target.join("b.txt").exists() && !target.join("sub").exists());
    undo(&undone)?;
    assert!(
        target.join("b.txt").exists() && !b.exists(),
        "rétablir le déplacement"
    );
    Ok(())
}

#[test]
fn undo_never_touches_preexisting_targets() -> Res {
    let _com = ComApartment::sta()?;
    let dir = tempfile::tempdir()?;
    // Copier « d » dans un dossier qui contient déjà un « d » : fusion.
    let src = dir.path().join("src").join("d");
    std::fs::create_dir_all(&src)?;
    std::fs::write(src.join("new.txt"), b"n")?;
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(dest.join("d"))?;
    std::fs::write(dest.join("d").join("old.txt"), b"o")?;
    let out = perform(
        &FileOp::Copy {
            items: vec![src.clone()],
            dest: dest.clone(),
        },
        SILENT,
    )?;
    assert!(dest.join("d").join("new.txt").exists());
    if let Some(FileOp::Delete { items, .. }) = &out.undo {
        assert!(
            !items.contains(&dest.join("d")),
            "le dossier fusionné existait avant : son annulation le supprimerait : {items:?}"
        );
    }
    Ok(())
}

/// Mise à la corbeille puis restauration : la corbeille de l'utilisateur est inchangée à la fin.
#[test]
fn undo_redo_recycle_and_copy() -> Res {
    let _com = ComApartment::sta()?;
    let dir = tempfile::tempdir()?;
    let f = dir.path().join("à recycler.txt");
    std::fs::write(&f, b"contenu")?;
    let d = dir.path().join("dossier");
    std::fs::create_dir(&d)?;
    std::fs::write(d.join("x.txt"), b"x")?;

    let out = perform(
        &FileOp::Delete {
            items: vec![f.clone(), d.clone()],
            permanent: false,
        },
        SILENT,
    )?;
    assert!(!f.exists() && !d.exists());
    let Some(FileOp::Restore { pairs }) = &out.undo else {
        panic!("la mise à la corbeille doit être annulable : {:?}", out.undo);
    };
    assert_eq!(pairs.len(), 2, "{pairs:?}");
    assert!(pairs.iter().all(|(bin, _)| bin.exists()), "{pairs:?}");
    let restored = undo(&out)?;
    assert_eq!(std::fs::read(&f)?, b"contenu", "annuler la suppression");
    assert!(d.join("x.txt").exists());
    for (bin, _) in pairs {
        assert!(!bin.exists());
        let info = bin.with_file_name(
            bin.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.replacen("$R", "$I", 1))
                .unwrap_or_default(),
        );
        assert!(!info.exists(), "fiche $I restée : {}", info.display());
    }
    // Rétablir (corbeille) puis annuler encore : retour à l'état initial.
    let again = undo(&restored)?;
    assert!(!f.exists());
    undo(&again)?;
    assert!(f.exists() && d.exists());

    // Copier puis annuler (corbeille) puis rétablir (restauration).
    let target = dir.path().join("cible");
    std::fs::create_dir(&target)?;
    let out = perform(
        &FileOp::Copy {
            items: vec![f.clone()],
            dest: target.clone(),
        },
        SILENT,
    )?;
    let copy = target.join("à recycler.txt");
    assert!(copy.exists());
    let undone = undo(&out)?;
    assert!(!copy.exists() && f.exists(), "annuler la copie");
    undo(&undone)?;
    assert!(copy.exists(), "rétablir la copie");

    // Restauration impossible si un élément du même nom est apparu entre-temps.
    let out = perform(
        &FileOp::Delete {
            items: vec![copy.clone()],
            permanent: false,
        },
        SILENT,
    )?;
    std::fs::write(&copy, b"nouveau")?;
    assert!(undo(&out).is_err());
    assert_eq!(std::fs::read(&copy)?, b"nouveau", "jamais écrasé");
    // Nettoyage de la corbeille : supprimer définitivement l'élément resté.
    if let Some(FileOp::Restore { pairs }) = &out.undo {
        for (bin, _) in pairs {
            std::fs::remove_file(bin)?;
            if let Some(n) = bin.file_name().and_then(|n| n.to_str()) {
                let _ = std::fs::remove_file(bin.with_file_name(n.replacen("$R", "$I", 1)));
            }
        }
    }
    Ok(())
}

/// Déplacer « d » dans un dossier qui a déjà un « d » fusionne les deux : le dossier source
/// disparaît. L'annulation doit le recréer.
#[test]
fn undo_of_a_merging_move_recreates_the_source_folder() -> Res {
    let _com = ComApartment::sta()?;
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("src").join("d");
    std::fs::create_dir_all(src.join("sous"))?;
    std::fs::write(src.join("new.txt"), b"n")?;
    std::fs::write(src.join("sous").join("x.txt"), b"x")?;
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(dest.join("d"))?;
    std::fs::write(dest.join("d").join("old.txt"), b"o")?;
    let out = perform(
        &FileOp::Move {
            items: vec![src.clone()],
            dest: dest.clone(),
        },
        SILENT,
    )?;
    assert!(!src.exists() && dest.join("d").join("new.txt").exists());
    undo(&out)?;
    assert_eq!(std::fs::read(src.join("new.txt"))?, b"n");
    assert_eq!(std::fs::read(src.join("sous").join("x.txt"))?, b"x");
    assert_eq!(
        std::fs::read(dest.join("d").join("old.txt"))?,
        b"o",
        "ce qui existait avant reste en place"
    );
    assert!(!dest.join("d").join("new.txt").exists());
    Ok(())
}

/// Un élément disparu entre-temps n'empêche pas d'annuler le déplacement des autres.
#[test]
fn undo_skips_items_that_are_gone() -> Res {
    let _com = ComApartment::sta()?;
    let dir = tempfile::tempdir()?;
    let target = dir.path().join("cible");
    std::fs::create_dir(&target)?;
    let items: Vec<_> = ["a.txt", "b.txt", "c.txt"].map(|n| dir.path().join(n)).to_vec();
    for i in &items {
        std::fs::write(i, b"x")?;
    }
    let out = perform(
        &FileOp::Move {
            items: items.clone(),
            dest: target.clone(),
        },
        SILENT,
    )?;
    std::fs::remove_file(target.join("a.txt"))?;
    let undone = undo(&out)?;
    assert!(items[1].exists() && items[2].exists());
    assert!(undone.note.is_some(), "l'élément absent est signalé");
    // Plus aucun élément à déplacer : échec clair, et rien à retenter.
    let op = out.undo.as_ref().ok_or("inverse")?;
    assert!(perform(op, SILENT).is_err());
    assert!(op.remaining().is_none());
    Ok(())
}

#[test]
fn remaining_keeps_what_is_still_in_place() -> Res {
    let dir = tempfile::tempdir()?;
    let here = dir.path().join("ici.txt");
    std::fs::write(&here, b"x")?;
    let gone = dir.path().join("parti.txt");
    let op = FileOp::MoveTo {
        pairs: vec![(here.clone(), gone.clone()), (gone.clone(), here.clone())],
    };
    let Some(FileOp::MoveTo { pairs }) = op.remaining() else {
        panic!("un déplacement reste à faire");
    };
    assert_eq!(pairs, vec![(here, gone.clone())]);
    let op = FileOp::Delete {
        items: vec![gone],
        permanent: false,
    };
    assert!(op.remaining().is_none());
    Ok(())
}

/// Ctrl+C puis Ctrl+V dans le même dossier : l'objet de données du Shell suffit à le reconnaître.
#[test]
fn copying_shell_data_in_place_duplicates_the_file() -> Res {
    use fx_win::fileop::{Source, copy_or_move};
    let _ole = fx_win::com::OleApartment::init()?;
    let dir = tempfile::tempdir()?;
    let f = dir.path().join("a.txt");
    std::fs::write(&f, b"contenu")?;
    let data = fx_win::dragdrop::data_object(std::slice::from_ref(&f))?;
    let out = copy_or_move(Source::Data(&data), dir.path(), false, SILENT)?;
    assert_eq!(out.created.len(), 1);
    assert_ne!(out.created[0], f);
    assert_eq!(std::fs::read(&out.created[0])?, b"contenu");
    // Couper-coller sur place : rien à faire, et surtout rien de perdu.
    let out = copy_or_move(Source::Data(&data), dir.path(), true, SILENT)?;
    assert!(out.created.is_empty() && f.exists());
    Ok(())
}

/// Un nom que Windows raccourcirait n'agit jamais sur le fichier voisin.
#[test]
fn trailing_dot_never_targets_the_neighbour() -> Res {
    let _com = ComApartment::sta()?;
    let dir = tempfile::tempdir()?;
    let neighbour = dir.path().join("facture.pdf");
    std::fs::write(&neighbour, b"important")?;
    let dotted = std::path::PathBuf::from(format!(r"\\?\{}.", neighbour.display()));
    std::fs::write(&dotted, b"leurre")?;
    let shown = std::path::PathBuf::from(format!("{}.", neighbour.display()));
    for permanent in [true, false] {
        let r = perform(
            &FileOp::Delete {
                items: vec![shown.clone()],
                permanent,
            },
            SILENT,
        );
        assert!(r.is_err(), "refusé");
    }
    assert!(fx_win::shell::open(&shown, None).is_err());
    assert_eq!(std::fs::read(&neighbour)?, b"important");
    std::fs::remove_file(&dotted)?;
    Ok(())
}
