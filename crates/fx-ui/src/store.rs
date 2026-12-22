//! Petits fichiers de l'utilisateur (favoris, session, apparence) : écriture sans perte.

use std::io::Write;
use std::path::Path;

/// Remplace `file` par `text` d'un seul coup : un arrêt brutal laisse l'ancien contenu ou le
/// nouveau, jamais un fichier vide ou coupé.
pub(crate) fn write(file: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Nom propre à ce processus : deux fenêtres peuvent enregistrer en même temps.
    let tmp = file.with_extension(format!("tmp{}", std::process::id()));
    let r = std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, file));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_file_and_leaves_nothing_behind() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("nouveau").join("favoris.txt");
        write(&file, "a\n")?;
        write(&file, "été\n")?;
        assert_eq!(std::fs::read_to_string(&file)?, "été\n");
        assert_eq!(std::fs::read_dir(dir.path().join("nouveau"))?.count(), 1);
        Ok(())
    }
}
