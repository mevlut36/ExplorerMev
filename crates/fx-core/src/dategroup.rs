//! Regroupement des éléments par date de modification, comme l'Explorateur de Windows dans le
//! dossier Téléchargements : « Aujourd'hui », « Hier », « Plus tôt cette semaine »…
//!
//! Logique pure sur des jours civils (jours depuis le 1er janvier 1970, heure locale) : la
//! conversion d'un FILETIME en jour local est faite par `fx_win::locale::local_date`.

/// Groupe de date, du plus récent au plus ancien (l'ordre des variantes est l'ordre d'affichage
/// d'un tri décroissant).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DateGroup {
    Today,
    Yesterday,
    EarlierThisWeek,
    LastWeek,
    EarlierThisMonth,
    LastMonth,
    EarlierThisYear,
    Older,
}

impl DateGroup {
    /// Libellé affiché dans l'en-tête de groupe.
    pub fn label(self) -> &'static str {
        match self {
            DateGroup::Today => "Aujourd'hui",
            DateGroup::Yesterday => "Hier",
            DateGroup::EarlierThisWeek => "Plus tôt cette semaine",
            DateGroup::LastWeek => "La semaine dernière",
            DateGroup::EarlierThisMonth => "Plus tôt ce mois-ci",
            DateGroup::LastMonth => "Le mois dernier",
            DateGroup::EarlierThisYear => "Plus tôt cette année",
            DateGroup::Older => "Il y a longtemps",
        }
    }
}

/// Jour civil (année, mois 1-12, jour 1-31).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Civil {
    /// Nombre de jours depuis le 1er janvier 1970 (algorithme de Howard Hinnant).
    pub fn days(self) -> i64 {
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let m = i64::from(self.month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }
}

/// Jour de la semaine d'un nombre de jours depuis 1970 : lundi = 0 … dimanche = 6 (le
/// 1er janvier 1970 était un jeudi).
fn weekday(days: i64) -> i64 {
    (days + 3).rem_euclid(7)
}

/// Groupe de `date` par rapport à `today`. La semaine commence le lundi. Une date future compte
/// comme aujourd'hui.
pub fn classify(date: Civil, today: Civil) -> DateGroup {
    let (d, t) = (date.days(), today.days());
    if d >= t {
        return DateGroup::Today;
    }
    if d == t - 1 {
        return DateGroup::Yesterday;
    }
    let week_start = t - weekday(t);
    if d >= week_start {
        return DateGroup::EarlierThisWeek;
    }
    if d >= week_start - 7 {
        return DateGroup::LastWeek;
    }
    if (date.year, date.month) == (today.year, today.month) {
        return DateGroup::EarlierThisMonth;
    }
    let (last_year, last_month) = if today.month == 1 {
        (today.year - 1, 12)
    } else {
        (today.year, today.month - 1)
    };
    if (date.year, date.month) == (last_year, last_month) {
        return DateGroup::LastMonth;
    }
    if date.year == today.year {
        return DateGroup::EarlierThisYear;
    }
    DateGroup::Older
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(year: i32, month: u32, day: u32) -> Civil {
        Civil { year, month, day }
    }

    #[test]
    fn day_numbers_match_known_dates() {
        assert_eq!(c(1970, 1, 1).days(), 0);
        assert_eq!(c(1970, 1, 2).days(), 1);
        assert_eq!(c(2000, 3, 1).days(), 11_017);
        assert_eq!(c(2026, 11, 24).days(), 20_781);
        assert_eq!(c(1969, 12, 31).days(), -1);
    }

    #[test]
    fn weekdays_start_on_monday() {
        // 24 novembre 2026 : un mardi ; 1er janvier 1970 : un jeudi.
        assert_eq!(weekday(c(2026, 11, 24).days()), 1);
        assert_eq!(weekday(0), 3);
        assert_eq!(weekday(c(2026, 11, 23).days()), 0);
        assert_eq!(weekday(c(2026, 11, 29).days()), 6);
    }

    #[test]
    fn groups_follow_the_explorer_rules() {
        // Aujourd'hui : jeudi 26 novembre 2026 (semaine du lundi 23).
        let today = c(2026, 11, 26);
        let g = |d: Civil| classify(d, today);
        assert_eq!(g(c(2026, 11, 26)), DateGroup::Today);
        assert_eq!(g(c(2026, 11, 27)), DateGroup::Today, "date future");
        assert_eq!(g(c(2026, 11, 25)), DateGroup::Yesterday);
        assert_eq!(g(c(2026, 11, 23)), DateGroup::EarlierThisWeek);
        assert_eq!(g(c(2026, 11, 22)), DateGroup::LastWeek, "dimanche précédent");
        assert_eq!(g(c(2026, 11, 16)), DateGroup::LastWeek);
        assert_eq!(g(c(2026, 11, 15)), DateGroup::EarlierThisMonth);
        assert_eq!(g(c(2026, 11, 1)), DateGroup::EarlierThisMonth);
        assert_eq!(g(c(2026, 10, 31)), DateGroup::LastMonth);
        assert_eq!(g(c(2026, 10, 1)), DateGroup::LastMonth);
        assert_eq!(g(c(2026, 9, 30)), DateGroup::EarlierThisYear);
        assert_eq!(g(c(2026, 1, 1)), DateGroup::EarlierThisYear);
        assert_eq!(g(c(2025, 12, 31)), DateGroup::Older);
    }

    #[test]
    fn a_week_can_straddle_two_months() {
        // Mardi 3 novembre 2026 : « la semaine dernière » commence en octobre.
        let today = c(2026, 11, 3);
        assert_eq!(classify(c(2026, 11, 2), today), DateGroup::Yesterday);
        assert_eq!(classify(c(2026, 10, 30), today), DateGroup::LastWeek);
        assert_eq!(classify(c(2026, 10, 26), today), DateGroup::LastWeek);
        assert_eq!(classify(c(2026, 10, 25), today), DateGroup::LastMonth);
    }

    #[test]
    fn january_looks_back_to_december_for_last_month() {
        let today = c(2027, 1, 20);
        assert_eq!(classify(c(2026, 12, 20), today), DateGroup::LastMonth);
        assert_eq!(classify(c(2026, 11, 20), today), DateGroup::Older);
        assert_eq!(classify(c(2027, 1, 5), today), DateGroup::EarlierThisMonth);
    }

    #[test]
    fn display_order_is_newest_first() {
        assert!(DateGroup::Today < DateGroup::Yesterday && DateGroup::LastMonth < DateGroup::Older);
        assert_eq!(DateGroup::Today.label(), "Aujourd'hui");
    }
}
