use std::{cell::Cell, num::NonZeroUsize, rc::Rc};

use drop_bomb::DropBomb;
use rowan::TextRange;

use crate::{
	SyntaxKind,
	SyntaxKind::*,
	TS,
	event::Event,
	syntax_error::{ExpectedSyntax, SyntaxError},
	token_set::SyntaxKindSet,
};

pub struct Parser {
	// TODO: remove all trivia before feeding to parser?
	kinds: Vec<SyntaxKind>,
	offset: usize,
	events: Vec<Event>,
	entered: u32,
	hints: Vec<(u32, TextRange, String)>,
	last_error_token: usize,
	expected_syntax_tracking_state: Rc<Cell<ExpectedSyntax>>,
	steps: Cell<u64>,
}

impl Parser {
	pub fn new(kinds: Vec<SyntaxKind>) -> Self {
		Self {
			kinds,
			offset: 0,
			events: vec![],
			entered: 0,
			last_error_token: 0,
			hints: vec![],
			expected_syntax_tracking_state: Rc::new(Cell::new(ExpectedSyntax::Unnamed(TS![]))),
			steps: Cell::new(0),
		}
	}
	fn clear_outdated_hints(&mut self) {
		let amount = self
			.hints
			.iter()
			.rev()
			.take_while(|h| h.0 > self.entered)
			.count();
		self.hints.truncate(self.hints.len() - amount);
	}
	fn clear_expected_syntaxes(&self) {
		self.expected_syntax_tracking_state
			.set(ExpectedSyntax::Unnamed(TS![]));
	}
	pub fn start(&mut self) -> Marker {
		let start_event_idx = self.events.len();
		self.events.push(Event::Pending);
		self.entered += 1;
		Marker::new(start_event_idx)
	}
	// pub fn start_ranger(&mut self) -> Ranger {
	// 	let pos = self.offset;
	// 	Ranger { pos }
	// }
	pub(crate) fn finish(self) -> Vec<Event> {
		self.events
	}

	pub(crate) fn expect(&mut self, kind: SyntaxKind) {
		self.expect_with_recovery_set(kind, TS![]);
	}

	pub(crate) fn expect_with_recovery_set(
		&mut self,
		kind: SyntaxKind,
		recovery_set: SyntaxKindSet,
	) {
		if self.at(kind) {
			if kind != EOF {
				self.bump();
			}
		} else {
			self.error_with_recovery_set(recovery_set);
		}
	}

	// pub(crate) fn expect_with_no_skip(&mut self, kind: SyntaxKind) {
	// 	if self.at(kind) {
	// 		self.bump();
	// 	} else {
	// 		self.error_with_no_skip();
	// 	}
	// }
	pub fn error_with_no_skip(&mut self) -> CompletedMarker {
		self.error_with_recovery_set(SyntaxKindSet::ALL)
	}

	pub fn error_with_recovery_set(&mut self, recovery_set: SyntaxKindSet) -> CompletedMarker {
		let expected = self.expected_syntax_tracking_state.get();
		self.expected_syntax_tracking_state
			.set(ExpectedSyntax::Unnamed(TS![]));

		if self.at_end() || self.at_ts(recovery_set) {
			let m = self.start();
			return m.complete_missing(self, expected);
		}

		let current_token = self.current();

		self.last_error_token = self.offset;

		let m = self.start();
		self.bump();
		let m = m.complete_unexpected(self, expected, current_token);
		self.clear_expected_syntaxes();
		m
	}
	pub(crate) fn bump_assert(&mut self, kind: SyntaxKind) {
		assert!(self.at(kind), "expected {kind:?}");
		self.bump_remap(self.current());
	}
	pub(crate) fn bump(&mut self) {
		self.bump_remap(self.current());
	}
	fn bump_remap(&mut self, kind: SyntaxKind) {
		assert_ne!(self.offset, self.kinds.len(), "already at end");
		self.events.push(Event::Token { kind });
		self.offset += 1;
		self.clear_expected_syntaxes();
	}
	fn step(&self) {
		use std::fmt::Write;
		let steps = self.steps.get();
		if steps >= 15_000_000 {
			let mut out = "seems like parsing is stuck".to_owned();
			{
				let last = 20;
				write!(out, "\n\nLast {last} events:").unwrap();
				for (i, event) in self
					.events
					.iter()
					.skip(self.events.len().saturating_sub(last))
					.enumerate()
				{
					write!(out, "\n{i}. {event:?}").unwrap();
				}
			}
			{
				let next = 20;
				write!(out, "\n\nNext {next} tokens:").unwrap();
				for (i, tok) in self.kinds.iter().skip(self.offset).take(next).enumerate() {
					write!(out, "\n{i}. {tok:?}").unwrap();
				}
			}
			panic!("{out}")
		}
		self.steps.set(steps + 1);
	}
	fn nth(&self, i: usize) -> SyntaxKind {
		self.step();
		let mut offset = self.offset;
		for _ in 0..i {
			offset += 1;
		}
		self.kinds.get(offset).copied().unwrap_or(EOF)
	}
	pub(crate) fn current(&self) -> SyntaxKind {
		self.nth(0)
	}
	#[must_use]
	pub(crate) fn expected_syntax_name(&self, name: &'static str) -> ExpectedSyntaxGuard {
		self.expected_syntax_tracking_state
			.set(ExpectedSyntax::Named(name));

		ExpectedSyntaxGuard::new(Rc::clone(&self.expected_syntax_tracking_state))
	}
	pub fn at(&self, kind: SyntaxKind) -> bool {
		self.nth_at(0, kind)
	}
	pub fn nth_at(&self, n: usize, kind: SyntaxKind) -> bool {
		if n == 0
			&& let ExpectedSyntax::Unnamed(kinds) = self.expected_syntax_tracking_state.get()
		{
			let kinds = kinds.with(kind);
			self.expected_syntax_tracking_state
				.set(ExpectedSyntax::Unnamed(kinds));
		}
		self.nth(n) == kind
	}
	pub fn at_ts(&self, set: SyntaxKindSet) -> bool {
		if let ExpectedSyntax::Unnamed(kinds) = self.expected_syntax_tracking_state.get() {
			let kinds = kinds.union(set);
			self.expected_syntax_tracking_state
				.set(ExpectedSyntax::Unnamed(kinds));
		}
		set.contains(self.current())
	}
	pub fn at_end(&self) -> bool {
		self.at(EOF)
	}
}
pub struct ExpectedSyntaxGuard {
	expected_syntax_tracking_state: Rc<Cell<ExpectedSyntax>>,
}

impl ExpectedSyntaxGuard {
	fn new(expected_syntax_tracking_state: Rc<Cell<ExpectedSyntax>>) -> Self {
		Self {
			expected_syntax_tracking_state,
		}
	}
}

impl Drop for ExpectedSyntaxGuard {
	fn drop(&mut self) {
		self.expected_syntax_tracking_state
			.set(ExpectedSyntax::Unnamed(TS![]));
	}
}

// pub struct Ranger {
// 	pub pos: usize,
// }
// impl Ranger {
// 	pub fn finish(self, p: &Parser) -> FinishedRanger {
// 		FinishedRanger {
// 			start_token: self.pos,
// 			end_token: self.pos.max(p.offset.saturating_sub(1)),
// 		}
// 	}
// }

pub struct FinishedRanger {
	pub start_token: usize,
	#[allow(dead_code)]
	pub end_token: usize,
}
impl FinishedRanger {
	#[allow(dead_code)]
	pub fn had_error_since(&self, p: &Parser) -> bool {
		p.last_error_token >= self.start_token
	}
}

#[must_use]
pub struct Marker {
	start_event_idx: usize,
	bomb: DropBomb,
}
impl Marker {
	fn new(pos: usize) -> Self {
		Self {
			start_event_idx: pos,
			bomb: DropBomb::new("marked dropped while not completed"),
		}
	}
	fn complete_raw(
		mut self,
		p: &mut Parser,
		kind: SyntaxKind,
		error: Option<SyntaxError>,
	) -> CompletedMarker {
		self.bomb.defuse();
		assert!(
			!kind.is_enum(),
			"{kind:?} is a enum kind, you should use variant kinds instead"
		);
		// TODO: is_lexer should return true if enum variant has #[regex]/#[token] over it, or it is defined as lexer error explicitly
		// debug_assert!(
		// 	!kind.is_lexer(),
		// 	"{kind:?} should be only emitted by lexer, not used directly"
		// );
		let event_at_pos = &mut p.events[self.start_event_idx];
		assert!(matches!(event_at_pos, Event::Pending));

		*event_at_pos = Event::Start {
			kind,
			forward_parent: None,
		};

		let finish_event_idx = p.events.len();
		p.events.push(Event::Finish {
			wrapper: None,
			error: error.map(Box::new),
		});
		p.entered -= 1;
		p.clear_outdated_hints();
		CompletedMarker {
			start_event_idx: self.start_event_idx,
			finish_event_idx,
		}
	}
	pub fn complete(self, p: &mut Parser, kind: SyntaxKind) -> CompletedMarker {
		self.complete_raw(p, kind, None)
	}
	pub fn complete_error(self, p: &mut Parser, msg: impl AsRef<str>) -> CompletedMarker {
		self.complete_raw(
			p,
			SyntaxKind::ERROR_CUSTOM,
			Some(SyntaxError::Custom {
				error: msg.as_ref().to_owned(),
			}),
		)
	}
	pub fn complete_missing(self, p: &mut Parser, expected: ExpectedSyntax) -> CompletedMarker {
		self.complete_raw(
			p,
			SyntaxKind::ERROR_MISSING_TOKEN,
			Some(SyntaxError::Missing { expected }),
		)
	}
	pub fn complete_unexpected(
		self,
		p: &mut Parser,
		expected: ExpectedSyntax,
		found: SyntaxKind,
	) -> CompletedMarker {
		self.complete_raw(
			p,
			SyntaxKind::ERROR_UNEXPECTED_TOKEN,
			Some(SyntaxError::Unexpected { expected, found }),
		)
	}

	pub fn forget(mut self, p: &mut Parser) {
		self.bomb.defuse();
		let event_at_pos = &mut p.events[self.start_event_idx];
		assert!(matches!(event_at_pos, Event::Pending));

		*event_at_pos = Event::Noop;
		p.entered -= 1;
		p.clear_outdated_hints();
	}
}
pub struct CompletedMarker {
	start_event_idx: usize,
	finish_event_idx: usize,
}
impl CompletedMarker {
	pub(super) fn precede(self, p: &mut Parser) -> Marker {
		let new_m = p.start();
		match &mut p.events[self.start_event_idx] {
			Event::Start { forward_parent, .. } => {
				*forward_parent = Some(
					NonZeroUsize::new(new_m.start_event_idx - self.start_event_idx).expect("!= 0"),
				);
			}
			_ => unreachable!(),
		}

		new_m
	}
	/// Create new node around existing marker
	/// If `previous_pos` is set - the wrapping node would not include everything that happened between wrapped node end and the current position of the parser
	fn wrap_raw(
		self,
		p: &mut Parser,
		kind: SyntaxKind,
		error: Option<SyntaxError>,
		previous_pos: bool,
	) -> Self {
		let new_m = p.start();
		match &mut p.events[self.start_event_idx] {
			Event::Start { forward_parent, .. } => {
				*forward_parent = Some(
					NonZeroUsize::new(new_m.start_event_idx - self.start_event_idx).expect("!= 0"),
				);
			}
			_ => unreachable!(),
		}

		let completed = new_m.complete_raw(p, kind, error);

		if previous_pos {
			match &mut p.events[self.finish_event_idx] {
				Event::Finish {
					wrapper,
					error: _error,
				} => {
					*wrapper = Some(
						NonZeroUsize::new(completed.finish_event_idx - self.finish_event_idx)
							.expect("!= 0"),
					);
				}
				_ => unreachable!(),
			}
		}
		completed
	}
	pub fn wrap(self, p: &mut Parser, kind: SyntaxKind, previous_pos: bool) -> Self {
		self.wrap_raw(p, kind, None, previous_pos)
	}
	pub fn wrap_error(self, p: &mut Parser, msg: impl AsRef<str>, previous_pos: bool) -> Self {
		self.wrap_raw(
			p,
			SyntaxKind::ERROR_CUSTOM,
			Some(SyntaxError::Custom {
				error: msg.as_ref().to_owned(),
			}),
			previous_pos,
		)
	}
}
