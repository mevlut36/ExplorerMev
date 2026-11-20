//! Formatage indépendant de la plateforme.

/// Taille à la manière de l'Explorateur en vue détails : kilo-octets arrondis au supérieur,
/// séparateur de milliers (espace fine insécable). « 0 Ko » pour un fichier vide.
pub fn size_kb(size: u64) -> String {
    let kb = size.div_ceil(1024);
    format!("{} Ko", group_thousands(kb))
}

pub fn group_thousands(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3 * 3);
    for (k, c) in s.chars().enumerate() {
        if k > 0 && (s.len() - k).is_multiple_of(3) {
            out.push('\u{202F}');
        }
        out.push(c);
    }
    out
}

/// Taille lisible, à la française : « 512 octets », « 12,4 Ko », « 3,0 Go ».
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["Ko", "Mo", "Go", "To", "Po"];
    if bytes < 1024 {
        return format!("{bytes} octets");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let s = if v < 100.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.0}")
    };
    format!("{} {}", s.replace('.', ","), UNITS[u])
}

/// Espace d'un lecteur à la manière de l'Explorateur : « 120 Go libres sur 476 Go ».
pub fn space_text(free: u64, total: u64) -> String {
    format!("{} libres sur {}", human_size(free), human_size(total))
}

/// Part occupée d'un lecteur, entre 0 et 1 (0 si la taille totale est nulle).
pub fn used_fraction(free: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (total.saturating_sub(free) as f64 / total as f64).clamp(0.0, 1.0) as f32
}

/// « 1 élément », « 12 345 éléments ».
pub fn item_count(n: usize) -> String {
    if n == 1 {
        "1 élément".into()
    } else {
        format!("{} éléments", group_thousands(n as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size_kb(0), "0 Ko");
        assert_eq!(size_kb(1), "1 Ko");
        assert_eq!(size_kb(1024), "1 Ko");
        assert_eq!(size_kb(1025), "2 Ko");
        assert_eq!(size_kb(1_048_576_000), "1\u{202F}024\u{202F}000 Ko");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_size(0), "0 octets");
        assert_eq!(human_size(1023), "1023 octets");
        assert_eq!(human_size(1536), "1,5 Ko");
        assert_eq!(human_size(13_002_342), "12,4 Mo");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3,0 Go");
        assert_eq!(human_size(500 * 1024 * 1024), "500 Mo");
    }

    #[test]
    fn drive_space() {
        let go = 1024u64 * 1024 * 1024;
        assert_eq!(space_text(120 * go, 476 * go), "120 Go libres sur 476 Go");
        assert_eq!(space_text(0, 500 * 1024 * 1024), "0 octets libres sur 500 Mo");
        assert!((used_fraction(25, 100) - 0.75).abs() < 1e-6);
        assert_eq!(used_fraction(0, 0), 0.0);
        // Libre > total (quotas, valeurs incohérentes) : jamais hors de [0, 1].
        assert_eq!(used_fraction(200, 100), 0.0);
        assert_eq!(used_fraction(0, 100), 1.0);
    }

    #[test]
    fn counts() {
        assert_eq!(item_count(1), "1 élément");
        assert_eq!(item_count(0), "0 éléments");
        assert_eq!(item_count(100_000), "100\u{202F}000 éléments");
    }
}
