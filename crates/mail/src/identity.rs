// RFC 5322 §§3.2, 3.6.4, 4.4 and 4.5.4: obsolete local-part/domain
// productions remain valid. CFWS is not part of the identifier's identity.
pub(crate) fn message_id(raw: &str) -> Option<String> {
    let mut p = Parser {
        bytes: raw.as_bytes(),
        pos: 0,
    };
    p.cfws()?;
    let bracketed = p.eat(b'<');
    let mut id = p.words(true)?;
    p.expect(b'@')?;
    id.push('@');
    p.cfws()?;
    if p.peek() == Some(b'[') {
        id.push_str(&p.delimited(b'[', b']')?);
        p.cfws()?;
    } else {
        id.push_str(&p.words(false)?);
    }
    if bracketed {
        p.expect(b'>')?;
    }
    p.cfws()?;
    (p.pos == p.bytes.len()).then_some(id)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, b: u8) -> Option<()> {
        self.eat(b).then_some(())
    }
    fn fws(&mut self) -> Option<()> {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t')) {
                self.pos += 1;
            }
            if self.peek() != Some(b'\r') {
                break;
            }
            self.pos += 1;
            self.expect(b'\n')?;
            if !matches!(self.peek(), Some(b' ' | b'\t')) {
                return None;
            }
        }
        Some(())
    }
    fn cfws(&mut self) -> Option<()> {
        loop {
            self.fws()?;
            if !self.eat(b'(') {
                return Some(());
            }
            let mut depth = 1usize;
            while depth > 0 {
                self.fws()?;
                match self.peek()? {
                    b'(' => {
                        depth += 1;
                        self.pos += 1;
                    }
                    b')' => {
                        depth -= 1;
                        self.pos += 1;
                    }
                    b'\\' => {
                        self.pos += 1;
                        self.escaped()?;
                    }
                    b if text_byte(b) => self.pos += 1,
                    _ => return None,
                }
            }
        }
    }
    fn escaped(&mut self) -> Option<u8> {
        let b = self.peek()?;
        if !b.is_ascii() {
            return None;
        }
        self.pos += 1;
        Some(b)
    }
    fn delimited(&mut self, open: u8, close: u8) -> Option<String> {
        self.expect(open)?;
        let mut out = String::from(open as char);
        loop {
            let b = self.peek()?;
            if b == close {
                self.pos += 1;
                out.push(close as char);
                return Some(out);
            }
            if b == b'\\' {
                self.pos += 1;
                out.push('\\');
                out.push(self.escaped()? as char);
            } else if matches!(b, b' ' | b'\t' | b'\r') {
                let start = self.pos;
                self.fws()?;
                for &b in &self.bytes[start..self.pos] {
                    if b != b'\r' && b != b'\n' {
                        out.push(b as char);
                    }
                }
            } else if text_byte(b) && !(open == b'[' && b == b'[') {
                self.pos += 1;
                out.push(b as char);
            } else {
                return None;
            }
        }
    }
    fn words(&mut self, quoted: bool) -> Option<String> {
        let mut out = String::new();
        loop {
            self.cfws()?;
            if quoted && self.peek() == Some(b'"') {
                out.push_str(&self.delimited(b'"', b'"')?);
            } else {
                let start = self.pos;
                while self.peek().is_some_and(atom_byte) {
                    self.pos += 1;
                }
                if self.pos == start {
                    return None;
                }
                out.push_str(std::str::from_utf8(&self.bytes[start..self.pos]).ok()?);
            }
            self.cfws()?;
            if !self.eat(b'.') {
                return Some(out);
            }
            out.push('.');
        }
    }
}
fn atom_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~".contains(&b)
}
fn text_byte(b: u8) -> bool {
    matches!(b, 1..=8 | 11..=12 | 14..=31 | 33..=126 | 127)
}
