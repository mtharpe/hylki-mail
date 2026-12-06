//! One-time codes in new mail (#49): the "123456 is your verification code"
//! that a sign-in sends, found in a message's subject and preview so its
//! new-mail notification can offer to copy it (upstream hyprlab/hylki#723).
//!
//! A code is a short run of digits (`123456`, `123 456`, `123-456`, the
//! `123456` of `G-123456`), or of capitals and digits (`X7K9QP`), standing
//! near a word that says it is one: "code", "OTP", "PIN"… Mail with no such
//! word has no code, whatever numbers it holds: an invoice number or a
//! parcel's tracking number must not be offered. Only the subject and the
//! preview are read, so a code further down a long message is not seen.

/// Words that start a word that says a code is near: "code" covers
/// "codes" and the German, French and Dutch "Code".
const STRONG_PREFIX: &[&str] = &[
    "code",
    "passcode",
    "one-time",
    "one time",
    "otp",
    "2fa",
    "two-factor",
    "two factor",
    "security code",
    "código",
    "codice",
    "tunnusluku",
    "bestätigungscode",
    "verificatiecode",
    "vahvistuskoodi",
    "код",
    "пароль",
];

/// Words that must stand alone: "pin" in "spinning" or "pink" says
/// nothing, nor "kod" in "Kodak".
const STRONG_WHOLE: &[&str] = &["pin", "tan", "mfa", "kod", "kodu", "kodem"];

/// Words of scripts written without spaces, found anywhere.
const STRONG_ANYWHERE: &[&str] = &["验证码", "驗證碼", "校验码", "認証", "確認コード", "인증"];

/// Words that make a code likely but are common in ordinary account mail
/// ("sign in to view your statement"): they vouch only for a long code,
/// six digits or more, or capitals and digits.
const WEAK_PREFIX: &[&str] = &[
    "verif",
    "vérif",
    "authenticat",
    "sign-in",
    "sign in",
    "login",
    "log-in",
    "bestätigung",
    "verificatie",
    "vahvistus",
];

/// Mail that speaks of these offers a promo code, not a sign-in code. Each
/// starts a word ("promotion", "coupons"), never sits inside one: a
/// "compromised" account's code is a sign-in code (#79).
const PROMO: &[&str] = &[
    "promo",
    "coupon",
    "voucher",
    "discount",
    "rabatt",
    "gutschein",
    "descuento",
    "sconto",
    "réduction",
];

/// The word right before a number that says what else it is: "order
/// 5521093", "card ending 4821", "Reference 77120".
const NOT_A_CODE_AFTER: &[&str] = &[
    "order",
    "booking",
    "invoice",
    "account",
    "card",
    "ending",
    "ticket",
    "reference",
    "ref",
    "tracking",
    "member",
    "customer",
    "zip",
    "postcode",
    "postal",
    "phone",
    "tel",
    "fax",
    "call",
    "room",
    "flight",
    "seat",
    "version",
    "bestellung",
    "rechnung",
    "pedido",
    "ordine",
];

/// How far (in characters) a code may stand from the word that announces
/// it: "Your verification code for signing in to Example is: 123456".
const MAX_DISTANCE: usize = 80;

/// How close after "code" a number that reads as a year must stand to be
/// taken for a code: "code: 2041", "code is 2041".
const YEAR_DISTANCE: usize = 4;

/// How far before its word a year-like code leading a line may stand:
/// "2041 is your Example code".
const YEAR_LEAD_DISTANCE: usize = 24;

/// The words that tie a year-like code leading its line to the keyword
/// after it: "2041 is your code", "2041 ist Ihr Code", "2041 on koodisi".
const LINKS: &[&str] = &[
    " is ", " ist ", " es ", " est ", " è ", " on ", " är ", " jest ",
];

/// Whether `w` is spelled out in `lower` from char `i`.
fn starts_with_at(lower: &[char], i: usize, w: &str) -> bool {
    w.chars()
        .enumerate()
        .all(|(k, wc)| lower.get(i + k) == Some(&wc))
}

/// The one-time code in a new message, if it plainly carries one: the
/// candidate closest to a word that announces a code, with any space or
/// hyphen inside it taken out (`123 456` copies as `123456`).
///
/// `preview` may be empty (servers that give no preview); the subject alone
/// often carries the code. An encrypted message's preview marker holds none.
pub(crate) fn find_code(subject: &str, preview: &str) -> Option<String> {
    let preview = if crate::models::preview_is_encrypted(preview) {
        ""
    } else {
        preview
    };
    let text: Vec<char> = format!("{subject}\n{preview}").chars().collect();
    let lower: Vec<char> = text
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    // "% off" ends a word: "100% offline" is no sale (#81).
    let promo = (0..lower.len()).any(|i| {
        starts_with_at(&lower, i, "% off") && lower.get(i + 5).is_none_or(|c| !c.is_alphanumeric())
    }) || (0..lower.len()).any(|i| {
        (i == 0 || !lower[i - 1].is_alphanumeric())
            && PROMO.iter().any(|w| starts_with_at(&lower, i, w))
    });
    if promo {
        return None;
    }
    let keywords = keyword_spans(&lower);
    if keywords.is_empty() {
        return None;
    }
    candidates(&text)
        .into_iter()
        // A keyword's own letters are no code ("OTP2FA").
        .filter(|c| !keywords.iter().any(|k| c.start < k.end && k.start < c.end))
        .filter(|c| !NOT_A_CODE_AFTER.contains(&word_before(&lower, c.start).as_str()))
        .filter_map(|c| {
            let distance = |k: &Keyword| {
                if c.end <= k.start {
                    k.start - c.end
                } else {
                    c.start.saturating_sub(k.end)
                }
            };
            if c.year {
                // Taken for a code only straight after a strong word, or
                // leading a line that a strong word follows closely:
                // "2041 is your Example code" (#79).
                let after_code = keywords
                    .iter()
                    .any(|k| k.strong && k.end <= c.start && c.start - k.end <= YEAR_DISTANCE);
                let line_start = c.start == 0 || text[c.start - 1] == '\n';
                // ...and only when it is said to be one: "2041 is your
                // code", not "2024 Code of Conduct" (#81).
                let linked = LINKS.iter().any(|w| starts_with_at(&lower, c.end, w));
                let leads = line_start
                    && linked
                    && keywords.iter().any(|k| {
                        k.strong && c.end <= k.start && k.start - c.end <= YEAR_LEAD_DISTANCE
                    });
                return (after_code || leads).then_some((0, c));
            }
            let d = keywords
                .iter()
                .filter(|k| k.strong || c.long)
                .map(distance)
                .min()?;
            (d <= MAX_DISTANCE).then_some((d, c))
        })
        // The closest; the first of equals.
        .min_by_key(|(distance, c)| (*distance, c.start))
        .map(|(_, c)| c.code)
}

/// The alphabetic word that ends just before `start`, past spaces and the
/// marks that sit between a label and its number ("order: 123", "no. 5").
fn word_before(lower: &[char], start: usize) -> String {
    let mut i = start;
    while i > 0 && matches!(lower[i - 1], ' ' | ':' | '.' | '-') {
        i -= 1;
    }
    let end = i;
    while i > 0 && lower[i - 1].is_alphabetic() {
        i -= 1;
    }
    lower[i..end].iter().collect()
}

struct Keyword {
    start: usize,
    end: usize,
    /// Says "code" outright, rather than "sign in" or "verify".
    strong: bool,
}

/// Where the words that announce a code are, as char indices.
fn keyword_spans(lower: &[char]) -> Vec<Keyword> {
    let word_start = |i: usize| i == 0 || !lower[i - 1].is_alphanumeric();
    let word_end = |i: usize| i >= lower.len() || !lower[i].is_alphanumeric();
    let at = |i: usize, w: &str| {
        let mut n = 0;
        for (k, wc) in w.chars().enumerate() {
            if lower.get(i + k) != Some(&wc) {
                return None;
            }
            n += 1;
        }
        Some(i + n)
    };
    let mut spans = Vec::new();
    for i in 0..lower.len() {
        let mut push = |end: Option<usize>, strong: bool| {
            if let Some(end) = end {
                spans.push(Keyword {
                    start: i,
                    end,
                    strong,
                });
            }
        };
        for w in STRONG_ANYWHERE {
            push(at(i, w), true);
        }
        if !word_start(i) {
            continue;
        }
        for w in STRONG_PREFIX {
            push(at(i, w), true);
        }
        for w in STRONG_WHOLE {
            push(at(i, w).filter(|&e| word_end(e)), true);
        }
        for w in WEAK_PREFIX {
            push(at(i, w), false);
        }
    }
    spans
}

struct Candidate {
    start: usize,
    end: usize,
    code: String,
    /// Six digits or more, or capitals and digits: unlikely by chance.
    long: bool,
    /// Four digits that read as a year, 1900 to 2099.
    year: bool,
}

/// Every run of characters that could be a code, where it stands.
fn candidates(text: &[char]) -> Vec<Candidate> {
    let alnum = |c: char| c.is_ascii_alphanumeric();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < text.len() {
        if alnum(text[i]) {
            let start = i;
            while i < text.len() && alnum(text[i]) {
                i += 1;
            }
            // Letters of other scripts glued to it make it part of a word.
            let glued = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
            if !glued(start.checked_sub(1).and_then(|p| text.get(p))) && !glued(text.get(i)) {
                runs.push((start, i));
            }
        } else {
            i += 1;
        }
    }
    let digits = |(s, e): (usize, usize)| text[s..e].iter().all(char::is_ascii_digit);
    let mut out = Vec::new();
    let mut r = 0;
    while r < runs.len() {
        let (s, e) = runs[r];
        // "123 456", "123-456", "1234 5678": two equal groups of digits
        // (a phone's "555-1234" is not).
        if let Some(&(s2, e2)) = runs.get(r + 1) {
            let sep = s2 == e + 1 && matches!(text[e], ' ' | '-');
            let (a, b) = (e - s, e2 - s2);
            if sep && digits((s, e)) && digits((s2, e2)) && a == b && (3..=4).contains(&a) {
                if standalone(text, s, e2) {
                    out.push(Candidate {
                        start: s,
                        end: e2,
                        code: text[s..e].iter().chain(&text[s2..e2]).collect(),
                        long: true,
                        year: false,
                    });
                }
                // Either way, neither group is a code of its own.
                r += 2;
                continue;
            }
        }
        if let Some((long, year)) = plausible(&text[s..e]) {
            if standalone(text, s, e) {
                out.push(Candidate {
                    start: s,
                    end: e,
                    code: text[s..e].iter().collect(),
                    long,
                    year,
                });
            }
        }
        r += 1;
    }
    out
}

/// Whether a run of letters and digits has the look of a code, and if so
/// whether it is long (see [`Candidate`]) and whether it reads as a year.
fn plausible(run: &[char]) -> Option<(bool, bool)> {
    let n = run.len();
    if run.iter().all(char::is_ascii_digit) {
        let year = n == 4 && matches!(run[..2], ['1', '9'] | ['2', '0']);
        return (4..=8).contains(&n).then_some((n >= 6, year));
    }
    // Capitals and digits, both: "X7K9QP", Steam's "F7K2M". Not a word in
    // capitals ("CODE").
    let code = (5..=10).contains(&n)
        && run.iter().any(char::is_ascii_digit)
        && run.iter().any(char::is_ascii_uppercase)
        && run
            .iter()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
    code.then_some((true, false))
}

/// Whether the run at `start..end` stands alone, rather than inside an
/// amount, a date, a time, a phone number, an order number or a link.
fn standalone(text: &[char], start: usize, end: usize) -> bool {
    let before = start.checked_sub(1).map(|i| text[i]);
    let before2 = start.checked_sub(2).map(|i| text[i]);
    let after = text.get(end).copied();
    let after2 = text.get(end + 1).copied();
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    // 12.50, 10:30, 01/02, 1,000, 555-1234 on either side.
    let joins = |c: Option<char>| matches!(c, Some('.' | ':' | '/' | ',' | '-'));
    if (joins(before) && digit(before2)) || (joins(after) && digit(after2)) {
        return false;
    }
    // A phone number written with spaces: "040 123 4567", "(555) 123 4567".
    if (before == Some(' ') && (digit(before2) || before2 == Some(')')))
        || (after == Some(' ') && digit(after2))
        || before == Some('(')
    {
        return false;
    }
    // "$1234", "€ 1234", "#123456", "+358…", "50%", "id=123456", "/123456".
    let money = |c: Option<char>| matches!(c, Some('$' | '€' | '£' | '¥' | '₹'));
    if money(before) || (before == Some(' ') && money(before2)) {
        return false;
    }
    if matches!(before, Some('#' | '+' | '=' | '/' | '&' | '?' | '_' | '@'))
        || matches!(after, Some('%' | '@' | '_' | '='))
    {
        return false;
    }
    // "ABC-123456" is a reference; "G-123456" is Google's code.
    if before == Some('-') {
        let mut i = start - 1;
        let mut letters = 0;
        while i > 0 && text[i - 1].is_ascii_alphanumeric() {
            i -= 1;
            letters += 1;
        }
        return letters == 1 && text[start - 2].is_ascii_uppercase();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::find_code;

    fn code(subject: &str, preview: &str) -> Option<String> {
        find_code(subject, preview)
    }

    #[test]
    fn the_code_in_the_subject() {
        assert_eq!(
            code("123456 is your verification code", "").as_deref(),
            Some("123456")
        );
        assert_eq!(
            code("Your Example sign-in code: 4821", "").as_deref(),
            Some("4821")
        );
    }

    #[test]
    fn the_code_in_the_preview() {
        assert_eq!(
            code(
                "Confirm your email address",
                "Hi Sam, your verification code is 739 204. It expires in 10 minutes."
            )
            .as_deref(),
            Some("739204")
        );
        assert_eq!(
            code(
                "Security alert",
                "Use this one-time passcode to finish signing in: 581290"
            )
            .as_deref(),
            Some("581290")
        );
    }

    #[test]
    fn grouped_and_prefixed_codes_copy_as_digits() {
        assert_eq!(
            code("Verification code", "Code: 123-456").as_deref(),
            Some("123456")
        );
        assert_eq!(
            code("G-482913 is your Google verification code", "").as_deref(),
            Some("482913")
        );
    }

    #[test]
    fn letters_and_digits_together() {
        assert_eq!(
            code("Your login code", "Enter X7K9QP to continue.").as_deref(),
            Some("X7K9QP")
        );
    }

    #[test]
    fn the_number_closest_to_the_word_wins() {
        assert_eq!(
            code(
                "Account 88213 notice",
                "Your 2FA code is 310957. Reference 77120 for support."
            )
            .as_deref(),
            Some("310957")
        );
    }

    #[test]
    fn other_languages() {
        assert_eq!(
            code("Ihr Bestätigungscode", "Ihr Code lautet 902341.").as_deref(),
            Some("902341")
        );
        assert_eq!(code("Tu código es 4417", "").as_deref(), Some("4417"));
        assert_eq!(code("您的验证码是 662810", "").as_deref(), Some("662810"));
        assert_eq!(code("Ваш код: 5518", "").as_deref(), Some("5518"));
    }

    #[test]
    fn mail_that_announces_no_code_has_none() {
        assert_eq!(
            code("Invoice 448812 from Acme", "Total due: $1,250.00"),
            None
        );
        assert_eq!(code("Lunch?", "How about 1230 at the usual place"), None);
        assert_eq!(
            code("Your order 5521093 has shipped", "Track it online."),
            None
        );
    }

    #[test]
    fn numbers_that_are_not_codes_are_passed_over() {
        // Amounts, dates, times, phones, years, references and links.
        for preview in [
            "Your code purchase of $4500 went through.",
            "Code review on 2026-11-30 at 10:30.",
            "Call our code line on +358401234567 or 555-1234.",
            "Code of conduct, updated 2024.",
            "Discount code applied: 15% off order #829102.",
            "Login from https://example.com/a?id=448812",
            "Login ticket ABC-882193 resolved.",
        ] {
            assert_eq!(code("Notice", preview), None, "{preview}");
        }
    }

    #[test]
    fn words_in_capitals_and_glued_words_are_not_codes() {
        assert_eq!(code("YOUR CODE EXPIRES SOON", ""), None);
        assert_eq!(code("Spinning class 4417", ""), None, "pin inside a word");
        assert_eq!(code("Barcode 773311", ""), None, "code inside a word");
    }

    #[test]
    fn phone_numbers_written_with_spaces_are_no_codes() {
        for preview in [
            "Call 040 123 4567 for login help with your code.",
            "Questions about your code? Call 800 555 1234.",
            "Code support: (555) 123 4567",
            "Your code card: 1234 5678 9012",
        ] {
            assert_eq!(code("Notice", preview), None, "{preview}");
        }
    }

    #[test]
    fn account_numbers_and_postcodes_near_a_sign_in_are_no_codes() {
        assert_eq!(
            code(
                "Sign in to view your statement",
                "For the card ending 4821."
            ),
            None
        );
        assert_eq!(code("New login near Berlin 10115", ""), None);
        assert_eq!(code("Please verify your order 5521093", ""), None);
        assert_eq!(code("Your code for booking 552109 is below", ""), None);
    }

    #[test]
    fn a_sign_in_word_vouches_for_a_long_code() {
        assert_eq!(
            code("Sign in to Example", "Enter 552901 to finish signing in.").as_deref(),
            Some("552901")
        );
    }

    #[test]
    fn promo_codes_are_not_one_time_codes() {
        assert_eq!(code("Use code SPRING25 for 25% off", ""), None);
        assert_eq!(code("Your promo code: 4417", ""), None);
        assert_eq!(code("A coupon code just for you", "Code: X7K9QP"), None);
    }

    #[test]
    fn a_code_that_reads_as_a_year_right_after_code_is_a_code() {
        assert_eq!(code("Your sign-in code: 2041", "").as_deref(), Some("2041"));
        assert_eq!(code("Your PIN is 1987", "").as_deref(), Some("1987"));
        assert_eq!(code("Code of conduct, updated 2024", ""), None);
    }

    #[test]
    fn a_compromised_account_is_no_promotion() {
        assert_eq!(
            code(
                "Your account may be compromised",
                "Account compromised, your code is 123456"
            )
            .as_deref(),
            Some("123456")
        );
        assert_eq!(code("Promotional offer: code 4417", ""), None);
        assert_eq!(code("Two coupons inside", "Code X7K9QP"), None);
        assert_eq!(code("Code SPRING25: 25% off", ""), None);
    }

    #[test]
    fn a_year_leading_a_title_is_no_code() {
        assert_eq!(code("2024 Code of Conduct", ""), None);
        assert_eq!(code("2024 Dress code", ""), None);
        assert_eq!(code("2041 ist Ihr Code", "").as_deref(), Some("2041"));
    }

    #[test]
    fn offline_is_no_sale() {
        assert_eq!(
            code("Works 100% offline", "Your code is 482913").as_deref(),
            Some("482913")
        );
        assert_eq!(code("Save 20% off: your code 482913", ""), None);
    }

    #[test]
    fn compound_words_for_a_code_are_strong() {
        assert_eq!(
            code("Ihr Bestätigungscode: 4417", "").as_deref(),
            Some("4417")
        );
        assert_eq!(code("Uw verificatiecode 5518", "").as_deref(), Some("5518"));
        assert_eq!(
            code("Vahvistuskoodisi on 7742", "").as_deref(),
            Some("7742")
        );
    }

    #[test]
    fn a_year_like_code_leading_its_subject_is_a_code() {
        assert_eq!(
            code("2041 is your Example code", "").as_deref(),
            Some("2041")
        );
        assert_eq!(code("Since 2019 we keep your code safe", ""), None);
    }

    #[test]
    fn five_character_codes_of_capitals_and_digits() {
        assert_eq!(
            code("Your Steam Guard code", "Login code: F7K2M").as_deref(),
            Some("F7K2M")
        );
    }

    #[test]
    fn a_code_far_from_its_word_is_not_trusted() {
        let far = format!("Verification {} 552901", "word ".repeat(30));
        assert_eq!(code("Hello", &far), None);
    }

    #[test]
    fn an_encrypted_preview_holds_no_code() {
        assert_eq!(code("Encrypted", crate::models::ENCRYPTED_PREVIEW), None);
    }
}
