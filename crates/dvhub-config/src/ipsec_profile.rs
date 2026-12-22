//! Prüfung einer Zeile aus `ipsec.conf` auf das, was strongSwan als root nachlädt oder ausführt (Gesamtreview T14-2, SI-5).
//!
//! Zerlegt wie strongSwan (`src/starter/parser/lexer.l`): Wörter, Zeichenketten in Anführungszeichen mit `\`-Escapes, `=`,
//! Kommentare. Zeichenketten über mehrere Zeilen und Fortsetzungen sind nicht erlaubt; dadurch genügt die Prüfung je Zeile.
//! Erste Linie beim Hochladen, beim Geräte-Tausch und vor dem Start – maßgeblich bleibt `packaging/dvhub-ipsec-link.sh`, das
//! strongSwan nur eine selbst geschriebene Fassung aus bekannten Einstellungen gibt.

const PREFIX: &str = "Blocked dangerous IPSec directive: ";

#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    Text(String),
    Eq,
}

/// `None`: Zeichenkette ohne Ende in dieser Zeile.
fn tokens(line: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut it = line.chars().peekable();
    while let Some(&c) = it.peek() {
        match c {
            ' ' | '\t' => {
                it.next();
            }
            '#' => break,
            '=' => {
                it.next();
                out.push(Token::Eq);
            }
            '"' => {
                it.next();
                let mut s = String::new();
                loop {
                    match it.next()? {
                        '"' => break,
                        '\\' => s.push(it.next()?),
                        c => s.push(c),
                    }
                }
                out.push(Token::Text(s));
            }
            _ => {
                let mut s = String::new();
                while let Some(&c) = it.peek() {
                    // `@#` am Wortanfang gehört zum Wort, sonst beginnt mit `#` ein Kommentar.
                    if matches!(c, ' ' | '\t' | '=' | '"') || (c == '#' && s != "@") {
                        break;
                    }
                    s.push(c);
                    it.next();
                }
                out.push(Token::Word(s));
            }
        }
    }
    Some(out)
}

/// Fehlertext, wenn die Zeile etwas Gefährliches oder nicht eindeutig Lesbares enthält. Nennt nie Werte.
pub fn line_error(raw: &str) -> Option<String> {
    let line = raw.trim_end_matches(['\r', '\n']);
    if line.chars().any(|c| c.is_control() && c != '\t') {
        return Some(format!("{PREFIX}control character"));
    }
    let Some(t) = tokens(line) else { return Some(format!("{PREFIX}unterminated or multi-line string")) };
    for (i, tok) in t.iter().enumerate() {
        let next_eq = t.get(i + 1) == Some(&Token::Eq);
        let (s, word) = match tok {
            Token::Word(s) => (s, true),
            Token::Text(s) => (s, false),
            Token::Eq => continue,
        };
        // Der Lexer kennt `include` an jeder Stelle, auch mitten in einem Wert.
        if s.eq_ignore_ascii_case("include") && (word || next_eq) {
            return Some(format!("{PREFIX}{}", if i == 0 && !next_eq { "include (top-level)" } else { "include" }));
        }
        if next_eq && ["leftupdown", "rightupdown"].iter().any(|k| s.eq_ignore_ascii_case(k)) {
            return Some(format!("{PREFIX}{s}"));
        }
        if word && i + 1 == t.len() && s.ends_with('\\') {
            return Some(format!("{PREFIX}line continuation"));
        }
    }
    None
}

/// Wie [`line_error`] für `ipsec.secrets`: dort ist nur das Nachladen gefährlich.
pub fn secrets_line_error(raw: &str) -> Option<String> {
    let t = raw.trim_start_matches(|c: char| c.is_whitespace() || c == '"');
    let hit = t.get(..7).is_some_and(|w| w.eq_ignore_ascii_case("include"))
        && t[7..].chars().next().is_none_or(|c| c.is_whitespace() || c == '"');
    hit.then(|| format!("{PREFIX}include in ipsec.secrets"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gefaehrliches_in_jeder_schreibweise() {
        for l in [
            "\tleftupdown=/tmp/x",
            "  RightUpDown = /tmp/x",
            "\t\"leftupdown\"=/tmp/x",
            "\t \"rightupdown\" \t= \"/tmp/x\"",
            "\t\"left\\updown\"=/tmp/x",
            "include /tmp/x",
            "  INCLUDE\t/tmp/x",
            "\tinclude=/tmp/x",
            "\tleftid=a include /tmp/x",
            "\tleftid=include /tmp/x",
            "conn include /tmp/x",
            "\t\"left\\",
            "\tleft\\",
            "\tleftid=\"a",
            "\tleftid=a leftupdown=/tmp/x",
            "\tleftid=a\u{b}b",
            "\tleftid=a\rleftupdown=/x",
        ] {
            let e = line_error(l);
            assert!(e.as_deref().is_some_and(|e| e.starts_with(PREFIX) && !e.contains("/tmp")), "{l:?}: {e:?}");
        }
        assert!(secrets_line_error("include /tmp/x").is_some());
        assert!(secrets_line_error("  \"include\" /tmp/x").is_some());
    }

    #[test]
    fn gueltige_zeilen() {
        for l in [
            "",
            "# leftupdown=/x und include /y",
            "version 2.0",
            "config setup",
            "conn dv-tunnel\r",
            "\tleft=%defaultroute # Kommentar \" offen",
            "\tleftid=\"C=DE, O=Muster \\\"X\\\", CN=include\"",
            "\trightid=@#6675",
            "\tike=aes256-sha256-modp2048!",
            "\tleftfirewall=yes",
            "\tleftdns=",
            "\tleftid=\"include\"",
        ] {
            assert_eq!(line_error(l), None, "{l:?}");
        }
        assert_eq!(secrets_line_error(": PSK \"include\""), None);
        assert_eq!(secrets_line_error("includes : PSK \"a\""), None);
    }
}
