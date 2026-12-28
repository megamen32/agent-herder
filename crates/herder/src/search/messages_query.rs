//! Pure FTS expression parsing and session-set SQL generation. SQLite still
//! interprets each phrase/NEAR leaf; no transcript text is combined here.
use std::collections::BTreeMap;

const MAX_TOKENS: usize = 256;
const MAX_NESTING: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ParseError {
    Syntax,
    Limit,
}

impl From<()> for ParseError {
    fn from(_: ()) -> Self { Self::Syntax }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    And,
    Or,
    Not,
}

#[derive(Debug)]
enum Expression<T> {
    Leaf(T),
    Binary(Operator, Box<Self>, Box<Self>),
}

impl<T> Expression<T> {
    fn binary(self, operator: Operator, right: Self) -> Self {
        Self::Binary(operator, Box::new(self), Box::new(right))
    }

    fn map<U>(self, convert: &mut impl FnMut(T) -> U) -> Expression<U> {
        match self {
            Self::Leaf(value) => Expression::Leaf(convert(value)),
            Self::Binary(operator, left, right) => Expression::Binary(
                operator,
                Box::new(left.map(convert)),
                Box::new(right.map(convert)),
            ),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Plan {
    pub(crate) terms: Vec<String>,
    expression: Expression<usize>,
}

impl Expression<usize> {
    fn holds(&self, term: &impl Fn(usize) -> bool) -> bool {
        match self {
            Self::Leaf(leaf) => term(*leaf),
            Self::Binary(Operator::And, left, right) => left.holds(term) && right.holds(term),
            Self::Binary(Operator::Or, left, right) => left.holds(term) || right.holds(term),
            Self::Binary(Operator::Not, left, right) => left.holds(term) && !right.holds(term),
        }
    }
}

impl Plan {
    fn new(expression: Expression<String>) -> Self {
        let mut terms = Vec::new();
        let mut positions = BTreeMap::new();
        let expression = expression.map(&mut |term| {
            *positions.entry(term.clone()).or_insert_with(|| {
                terms.push(term);
                terms.len() - 1
            })
        });
        Self { terms, expression }
    }

    pub(crate) fn all(terms: Vec<String>) -> Option<Self> {
        terms
            .into_iter()
            .map(Expression::Leaf)
            .reduce(|left, right| left.binary(Operator::And, right))
            .map(Self::new)
    }

    pub(super) fn parse(query: &str) -> Result<Self, ParseError> {
        let mut parser = Parser {
            query,
            tokens: tokens(query)?,
            cursor: 0,
            depth: 0,
        };
        let expression = parser.or()?;
        if parser.cursor != parser.tokens.len() {
            return Err(ParseError::Syntax);
        }
        Ok(Self::new(expression))
    }

    /// Whether a session that holds these terms belongs to the answer.
    pub(crate) fn holds(&self, term: &impl Fn(usize) -> bool) -> bool {
        self.expression.holds(term)
    }

    /// Each CTE has one session per set member. Evidence is propagated only
    /// through satisfied positive branches, so NOT cannot supply a snippet.
    pub(super) fn session_ctes(&self, scored: bool) -> String {
        let mut clauses = Vec::new();
        let root = emit(&self.expression, scored, &mut clauses);
        clauses.push(format!("eligible AS (SELECT session_ref FROM set_{root})"));
        if scored {
            clauses.push(format!("candidates AS (SELECT * FROM hits_{root})"));
        }
        clauses.join(", ")
    }
}

fn emit(expression: &Expression<usize>, scored: bool, clauses: &mut Vec<String>) -> usize {
    let (set, evidence) = match expression {
        Expression::Leaf(term) => (
            format!("SELECT DISTINCT session_ref FROM matches WHERE term_id={term}"),
            format!("SELECT * FROM matches WHERE term_id={term}"),
        ),
        Expression::Binary(operator, left, right) => {
            let left = emit(left, scored, clauses);
            let right = emit(right, scored, clauses);
            let operation = match operator {
                Operator::And => "INTERSECT",
                Operator::Or => "UNION",
                Operator::Not => "EXCEPT",
            };
            let set = format!(
                "SELECT session_ref FROM set_{left} {operation} SELECT session_ref FROM set_{right}"
            );
            let current = clauses.len();
            let mut evidence = format!(
                "SELECT * FROM hits_{left} WHERE session_ref IN (SELECT session_ref FROM set_{current})"
            );
            if *operator != Operator::Not {
                evidence.push_str(&format!(
                    " UNION SELECT * FROM hits_{right} WHERE session_ref IN (SELECT session_ref FROM set_{current})"
                ));
            }
            (set, evidence)
        }
    };
    let current = clauses.len();
    clauses.push(format!("set_{current} AS ({set})"));
    if scored {
        clauses.push(format!("hits_{current} AS ({evidence})"));
    }
    current
}

#[derive(Clone, Copy)]
struct Token<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

fn tokens(query: &str) -> Result<Vec<Token<'_>>, ParseError> {
    let mut result = Vec::new();
    let mut position = 0;
    while position < query.len() {
        let character = query[position..].chars().next().ok_or(())?;
        if character.is_whitespace() {
            position += character.len_utf8();
            continue;
        }
        let start = position;
        position += character.len_utf8();
        if character == '"' {
            loop {
                let next = query[position..].chars().next().ok_or(())?;
                position += next.len_utf8();
                if next == '"' {
                    if query[position..].starts_with('"') {
                        position += 1;
                    } else {
                        break;
                    }
                }
            }
        } else if !"(){}:+*^-".contains(character) {
            while let Some(next) = query[position..].chars().next() {
                if next.is_whitespace() || "\"(){}:+*^-".contains(next) {
                    break;
                }
                position += next.len_utf8();
            }
        }
        result.push(Token {
            text: &query[start..position],
            start,
            end: position,
        });
        if result.len() > MAX_TOKENS {
            return Err(ParseError::Limit);
        }
    }
    Ok(result)
}

fn string(token: &str) -> bool {
    !matches!(
        token,
        "AND" | "OR" | "NOT" | "(" | ")" | "{" | "}" | ":" | "+" | "*" | "^" | "-"
    )
}

struct Parser<'a> {
    query: &'a str,
    tokens: Vec<Token<'a>>,
    cursor: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.cursor).map(|token| token.text)
    }

    fn take(&mut self, value: &str) -> bool {
        if self.peek() == Some(value) {
            self.cursor += 1;
            true
        } else {
            false
        }
    }

    // SQLite FTS5 precedence: implicit AND > NOT > explicit AND > OR.
    // https://www.sqlite.org/fts5.html#fts5_boolean_operators
    fn or(&mut self) -> Result<Expression<String>, ParseError> {
        let mut expression = self.and()?;
        while self.take("OR") {
            expression = expression.binary(Operator::Or, self.and()?);
        }
        Ok(expression)
    }

    fn and(&mut self) -> Result<Expression<String>, ParseError> {
        let mut expression = self.not()?;
        while self.take("AND") {
            expression = expression.binary(Operator::And, self.not()?);
        }
        Ok(expression)
    }

    fn not(&mut self) -> Result<Expression<String>, ParseError> {
        let mut expression = self.implicit()?;
        while self.take("NOT") {
            expression = expression.binary(Operator::Not, self.implicit()?);
        }
        Ok(expression)
    }

    fn implicit(&mut self) -> Result<Expression<String>, ParseError> {
        let (mut expression, simple) = self.atom()?;
        while simple
            && self
                .peek()
                .is_some_and(|token| string(token) || matches!(token, "^" | "{" | "-"))
        {
            let (right, simple) = self.atom()?;
            // FTS does not insert implicit AND beside a parenthesized group.
            if !simple {
                return Err(ParseError::Syntax);
            }
            expression = expression.binary(Operator::And, right);
        }
        Ok(expression)
    }

    fn column_filter(&mut self) -> Option<String> {
        let start = self.cursor;
        let mut end = start;
        if self.tokens.get(end)?.text == "-" {
            end += 1;
        }
        if self.tokens.get(end)?.text == "{" {
            end += 1;
            let first = end;
            while self.tokens.get(end).is_some_and(|token| string(token.text)) {
                end += 1;
            }
            if end == first || self.tokens.get(end)?.text != "}" {
                return None;
            }
            end += 1;
        } else if string(self.tokens.get(end)?.text) {
            end += 1;
        } else {
            return None;
        }
        if self.tokens.get(end)?.text != ":" {
            return None;
        }
        self.cursor = end + 1;
        Some(self.query[self.tokens[start].start..self.tokens[end].end].to_owned())
    }

    fn atom(&mut self) -> Result<(Expression<String>, bool), ParseError> {
        if self.depth >= MAX_NESTING {
            return Err(ParseError::Limit);
        }
        self.depth += 1;
        let result = self.atom_inner();
        self.depth -= 1;
        result
    }

    fn atom_inner(&mut self) -> Result<(Expression<String>, bool), ParseError> {
        if let Some(prefix) = self.column_filter() {
            let (expression, simple) = self.atom()?;
            return Ok((
                expression.map(&mut |leaf| format!("{prefix} ({leaf})")),
                simple,
            ));
        }
        if self.take("(") {
            let expression = self.or()?;
            if !self.take(")") {
                return Err(ParseError::Syntax);
            }
            return Ok((expression, false));
        }
        let start = self.tokens.get(self.cursor).ok_or(())?.start;
        let initial = self.take("^");
        if !initial
            && self.peek() == Some("NEAR")
            && self
                .tokens
                .get(self.cursor + 1)
                .is_some_and(|token| token.text == "(")
        {
            self.cursor += 2;
            let mut depth = 1;
            while depth > 0 {
                match self.tokens.get(self.cursor).ok_or(())?.text {
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    _ => {}
                }
                self.cursor += 1;
            }
        } else {
            self.phrase_string()?;
            while self.take("+") {
                self.phrase_string()?;
            }
        }
        let end = self.tokens[self.cursor - 1].end;
        Ok((Expression::Leaf(self.query[start..end].to_owned()), true))
    }

    fn phrase_string(&mut self) -> Result<(), ParseError> {
        if !self.peek().is_some_and(string) {
            return Err(ParseError::Syntax);
        }
        self.cursor += 1;
        self.take("*");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_quoted_near_prefix_and_column_leaves() {
        let plan = Plan::parse(r#"("error occurred" rollback) OR content:NEAR(alpha beta, 2) OR ^gamma* OR "say ""hello""" + world"#).unwrap();
        assert_eq!(
            plan.terms,
            [
                r#""error occurred""#,
                "rollback",
                "content: (NEAR(alpha beta, 2))",
                "^gamma*",
                r#""say ""hello""" + world"#,
            ]
        );
        let plan = Plan::parse("{content}: (alpha AND beta) NOT -session_ref:gamma").unwrap();
        assert_eq!(
            plan.terms,
            [
                "{content}: (alpha)",
                "{content}: (beta)",
                "-session_ref: (gamma)"
            ]
        );
    }

    #[test]
    fn rejects_incomplete_booleans_and_invalid_implicit_groups() {
        for query in [
            "",
            "alpha AND",
            "NOT alpha",
            "(alpha OR beta",
            "alpha OR ()",
            "(alpha) beta",
            "alpha (beta)",
            "alpha content:(beta)",
            "\"unclosed",
            "alpha +",
            "NEAR(alpha beta",
        ] {
            assert!(Plan::parse(query).is_err(), "{query}");
        }
        assert!(Plan::parse(&format!("{}alpha{}", "(".repeat(65), ")".repeat(65))).is_err());
        assert!(Plan::parse(&"a ".repeat(257)).is_err());
    }
}
