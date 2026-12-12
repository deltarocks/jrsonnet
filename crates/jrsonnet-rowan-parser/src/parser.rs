use std::cell::Cell;

use crate::{
	AstToken, SyntaxKind,
	SyntaxKind::*,
	T, TS,
	event::Event,
	marker::{CompletedMarker, Parser},
	nodes::{BinaryOperatorKind, Literal, Number, Text, UnaryOperatorKind},
	syntax_error::ExpectedSyntax,
	token_set::SyntaxKindSet,
};

/// Parses the whole token stream as a jsonnet source file.
pub(crate) fn parse(kinds: Vec<SyntaxKind>) -> Vec<Event> {
	let mut p = Parser::new(kinds);
	source_file(&mut p);
	p.finish()
}

fn source_file(p: &mut Parser) {
	let m = p.start();
	expr(p);
	if !p.at(EOF) {
		let m = p.start();
		while !p.at(EOF) {
			p.bump();
		}
		m.complete_error(p, "unexpected tokens after end");
	}
	m.complete(p, SOURCE_FILE);
}

fn expr(p: &mut Parser) -> CompletedMarker {
	let m = p.start();
	while p.at(T![local]) || p.at(T![assert]) {
		let m = p.start();

		if p.at(T![local]) {
			p.bump();
			loop {
				if p.at(T![;]) {
					p.bump();
					break;
				}
				bind(p);

				if p.at(T![,]) {
					p.bump();
					continue;
				}
				p.expect(T![;]);
				break;
			}
			m.complete(p, STMT_LOCAL);
		} else {
			assertion(p);
			p.expect(T![;]);
			m.complete(p, STMT_ASSERT);
		}
	}
	match expr_binding_power(p, 0) {
		Ok(m) | Err(m) => m,
	};
	m.complete(p, EXPR)
}

fn expr_binding_power(
	p: &mut Parser,
	minimum_binding_power: u8,
) -> Result<CompletedMarker, CompletedMarker> {
	let mut lhs = lhs(p)?;

	while let Some(op) = BinaryOperatorKind::cast(p.current())
		.or_else(|| p.at(T!['{']).then_some(BinaryOperatorKind::MetaObjectApply))
	{
		let (left_binding_power, right_binding_power) = op.binding_power();
		if left_binding_power < minimum_binding_power {
			break;
		}

		let m = lhs.wrap(p, EXPR, false);

		// Object apply is not a real operator, we dont have something to bump
		if op != BinaryOperatorKind::MetaObjectApply {
			p.bump();
		}

		let m = m.precede(p);
		let parsed_rhs = if p.at(T![local]) || p.at(T![assert]) {
			expr(p);
			true
		} else {
			expr_binding_power(p, right_binding_power)
				.map(|v| v.precede(p).complete(p, EXPR))
				.is_ok()
		};
		lhs = m.complete(
			p,
			if op == BinaryOperatorKind::MetaObjectApply {
				EXPR_OBJ_EXTEND
			} else {
				EXPR_BINARY
			},
		);

		if !parsed_rhs {
			break;
		}
	}
	Ok(lhs)
}

const COMPSPEC: SyntaxKindSet = TS![for if];
fn compspec(p: &mut Parser) -> CompletedMarker {
	assert!(p.at_ts(COMPSPEC));
	if p.at(T![for]) {
		if p.nth_at(1, T!['[']) && p.nth_at(2, IDENT) && p.nth_at(3, T![']']) && p.nth_at(4, T![:])
		{
			let m = p.start();
			p.bump_assert(T![for]);
			p.bump_assert(T!['[']);
			name(p);
			p.expect(T![']']);
			visibility(p);
			destruct(p);
			p.expect(T![in]);
			expr(p);
			return m.complete(p, FOR_OBJ_SPEC);
		}
		let m = p.start();
		p.bump();
		destruct(p);
		p.expect(T![in]);
		expr(p);
		m.complete(p, FOR_SPEC)
	} else if p.at(T![if]) {
		let m = p.start();
		p.bump();
		expr(p);
		m.complete(p, IF_SPEC)
	} else {
		unreachable!()
	}
}

fn comma(p: &mut Parser) -> bool {
	comma_with_alternatives(p, TS![])
}
fn comma_with_alternatives(p: &mut Parser, set: SyntaxKindSet) -> bool {
	if p.at(T![,]) {
		p.bump();
		true
	} else if p.at_ts(set) {
		let _ex = p.expected_syntax_name("comma");
		p.expect_with_recovery_set(T![,], TS![]);
		true
	} else {
		false
	}
}

fn field_name(p: &mut Parser) {
	let _e = p.expected_syntax_name("field name");
	let m = p.start();
	if p.at(T!['[']) {
		p.bump();
		expr(p);
		p.expect(T![']']);
		m.complete(p, FIELD_NAME_DYNAMIC);
	} else if p.at(IDENT) {
		name(p);
		m.complete(p, FIELD_NAME_FIXED);
	} else if Text::can_cast(p.current()) {
		text(p);
		m.complete(p, FIELD_NAME_FIXED);
	} else {
		m.forget(p);
		// Recover with ::, :::
		p.error_with_recovery_set(TS![; : '(']);
	}
}
fn visibility(p: &mut Parser) {
	let m = p.start();
	if !p.at_ts(TS![:]) {
		// Bumping after the error would run past the end of the input.
		p.error_with_recovery_set(TS![=]);
		m.complete(p, VISIBILITY);
		return;
	}
	p.bump();
	'colons: {
		if !p.at_ts(TS![:]) {
			break 'colons;
		}
		p.bump();
		if !p.at_ts(TS![:]) {
			break 'colons;
		}
		p.bump();
	}
	m.complete(p, VISIBILITY);
}
fn assertion(p: &mut Parser) {
	let m = p.start();
	p.bump_assert(T![assert]);
	expr(p);
	if p.at(T![:]) {
		p.bump();
		expr(p);
	}
	m.complete(p, ASSERTION);
}
fn object(p: &mut Parser) -> CompletedMarker {
	let m_t = p.start();
	let m = p.start();
	p.bump_assert(T!['{']);

	let mut elems = 0;
	let mut compspecs = Vec::new();
	let mut asserts = Vec::new();
	loop {
		if p.at(T!['}']) {
			p.bump();
			break;
		}
		if p.at_ts(TS![for]) {
			if elems == 0 {
				let m = p.start();
				m.complete_missing(p, ExpectedSyntax::Named("field definition"));
			}
			while p.at_ts(COMPSPEC) {
				compspecs.push(compspec(p));
			}
			if comma_with_alternatives(p, TS![;]) {
				continue;
			}
			p.expect(R_BRACE);
			break;
		}
		let m = p.start();
		if p.at(T![local]) {
			obj_local(p);
			m.complete(p, MEMBER_BIND_STMT);
		} else if p.at(T![assert]) {
			assertion(p);
			asserts.push(m.complete(p, MEMBER_ASSERT_STMT));
		} else {
			field_name(p);
			if p.at(T![+]) {
				p.bump();
			}
			let params = if p.at(T!['(']) {
				params_desc(p);
				visibility(p);
				expr(p);
				true
			} else {
				visibility(p);
				if p.at(T![function]) {
					p.bump_assert(T![function]);
					params_desc(p);
					expr(p);
					true
				} else {
					expr(p);
					false
				}
			};
			elems += 1;

			if params {
				m.complete(p, MEMBER_FIELD_METHOD)
			} else {
				m.complete(p, MEMBER_FIELD_NORMAL)
			};
		}
		while p.at_ts(COMPSPEC) {
			compspecs.push(compspec(p));
		}
		if comma_with_alternatives(p, TS![;]) {
			continue;
		}
		p.expect(R_BRACE);
		break;
	}

	if elems > 1 && !compspecs.is_empty() {
		for errored in compspecs {
			errored.wrap_error(
				p,
				"compspec may only be used if there is only one object element",
				true,
			);
		}
		m.complete(p, OBJ_BODY_MEMBER_LIST);
	} else if !compspecs.is_empty() {
		for errored in asserts {
			errored.wrap_error(p, "asserts can't be used in object comprehensions", true);
		}
		m.complete(p, OBJ_BODY_COMP);
	} else {
		m.complete(p, OBJ_BODY_MEMBER_LIST);
	}
	m_t.complete(p, EXPR_OBJECT)
}
fn param(p: &mut Parser) {
	let m = p.start();
	destruct(p);
	if p.at(T![=]) {
		p.bump();
		expr(p);
	}
	m.complete(p, PARAM);
}
fn params_desc(p: &mut Parser) -> CompletedMarker {
	let m = p.start();
	// `function` without a parameter list is what the user has typed so far.
	if !p.at(T!['(']) {
		p.error_with_no_skip();
		return m.complete(p, PARAMS_DESC);
	}
	p.bump_assert(T!['(']);

	loop {
		if p.at(T![')']) {
			p.bump();
			break;
		}
		param(p);
		if comma(p) {
			continue;
		}
		p.expect(T![')']);
		break;
	}

	m.complete(p, PARAMS_DESC)
}
fn args_desc(p: &mut Parser) {
	let m = p.start();
	p.bump_assert(T!['(']);

	let started_named = Cell::new(false);
	let mut unnamed_after_named = Vec::new();

	loop {
		if p.at(T![')']) {
			break;
		}

		let m = p.start();
		if p.at(IDENT) && p.nth_at(1, T![=]) {
			name(p);
			p.bump();
			expr(p);
			m.complete(p, ARG);
			started_named.set(true);
		} else {
			expr(p);
			let arg = m.complete(p, ARG);
			if started_named.get() {
				unnamed_after_named.push(arg);
			}
		}
		if comma(p) {
			continue;
		}
		break;
	}
	p.expect(T![')']);
	if p.at(T![tailstrict]) {
		p.bump();
	}

	for errored in unnamed_after_named {
		errored.wrap_error(p, "can't use positional arguments after named", true);
	}

	m.complete(p, ARGS_DESC);
}

fn array(p: &mut Parser) -> CompletedMarker {
	// Start the list node
	let m = p.start();
	p.bump_assert(T!['[']);

	let mut compspecs = Vec::new();
	let mut elems = 0;

	loop {
		if p.at(T![']']) {
			p.bump();
			break;
		}
		if elems != 0 && p.at_ts(TS![for]) {
			while p.at_ts(COMPSPEC) {
				compspecs.push(compspec(p));
			}
			if comma(p) {
				continue;
			}
			p.expect(T![']']);
			break;
		}
		expr(p);
		elems += 1;
		while p.at_ts(COMPSPEC) {
			compspecs.push(compspec(p));
		}
		if comma(p) {
			continue;
		}
		p.expect(T![']']);
		break;
	}

	if elems > 1 && !compspecs.is_empty() {
		for spec in compspecs {
			spec.wrap_error(
				p,
				"compspec may only be used if there is only one array element",
				true,
			);
		}

		m.complete(p, EXPR_ARRAY)
	} else if !compspecs.is_empty() {
		m.complete(p, EXPR_ARRAY_COMP)
	} else {
		m.complete(p, EXPR_ARRAY)
	}
}
/// Returns true if it was slice, false if just index
#[must_use]
fn slice_desc_or_index(p: &mut Parser) -> bool {
	let m = p.start();
	p.bump();
	// Start
	if !p.at(T![:]) {
		expr(p);
	}
	if p.at(T![:]) {
		p.bump();
		// End
		if !p.at_ts(TS![']' :]) {
			expr(p).wrap(p, SLICE_DESC_END, true);
		}
		if p.at(T![:]) {
			p.bump();
			// Step
			if !p.at(T![']']) {
				expr(p).wrap(p, SLICE_DESC_STEP, true);
			}
		}
	} else {
		// It was not a slice
		p.expect(T![']']);
		m.forget(p);
		return false;
	}
	p.expect(T![']']);
	m.complete(p, SLICE_DESC);
	true
}

fn suffix(p: &mut Parser) {
	loop {
		let start = p.start();
		let _marker: CompletedMarker = if p.at(T![?]) {
			p.bump();
			p.expect(T![.]);
			if p.at(IDENT) {
				name(p);
				start.complete(p, SUFFIX_INDEX)
			} else if p.at(T!['[']) {
				p.bump();
				expr(p);
				p.expect(T![']']);
				start.complete(p, SUFFIX_INDEX_EXPR)
			} else {
				start.complete_missing(p, ExpectedSyntax::Named("index"))
			}
		} else if p.at(T![.]) {
			p.bump();
			name(p);
			start.complete(p, SUFFIX_INDEX)
		} else if p.at(T!['[']) {
			if slice_desc_or_index(p) {
				start.complete(p, SUFFIX_SLICE)
			} else {
				start.complete(p, SUFFIX_INDEX_EXPR)
			}
		} else if p.at(T!['(']) {
			args_desc(p);
			start.complete(p, SUFFIX_APPLY)
		} else {
			start.forget(p);
			break;
		};
	}
}

fn lhs(p: &mut Parser) -> Result<CompletedMarker, CompletedMarker> {
	let lhs = lhs_basic(p)?;

	suffix(p);

	Ok(lhs)
}
fn name(p: &mut Parser) {
	let m = p.start();
	p.expect(IDENT);
	m.complete(p, NAME);
}
fn destruct_rest(p: &mut Parser) {
	let m = p.start();
	p.bump_assert(T![...]);
	if p.at(IDENT) {
		p.bump();
	}
	m.complete(p, DESTRUCT_REST);
}
fn destruct_object_field(p: &mut Parser) {
	let m = p.start();
	name(p);
	if p.at(T![:]) {
		p.bump();
		destruct(p);
	}
	if p.at(T![=]) {
		p.bump();
		expr(p);
	}
	m.complete(p, DESTRUCT_OBJECT_FIELD);
}
fn obj_local(p: &mut Parser) {
	let m = p.start();
	p.bump_assert(T![local]);
	bind(p);
	m.complete(p, OBJ_LOCAL);
}
fn destruct(p: &mut Parser) -> CompletedMarker {
	let m = p.start();
	let _ex = p.expected_syntax_name("destruction specifier");
	if p.at(T![?]) {
		p.bump();
		m.complete(p, DESTRUCT_SKIP)
	} else if p.at(T!['[']) {
		p.bump();
		// let mut had_rest = false;
		loop {
			if p.at(T![']']) {
				p.bump();
				break;
			} else if p.at(T![...]) {
				// let m_err = p.start_ranger();
				destruct_rest(p);
			// if had_rest {
			// 	p.custom_error(m_err.finish(p), "only one rest can be present in array");
			// }
			// had_rest = true;
			} else {
				destruct(p);
			}
			if p.at(T![,]) {
				p.bump();
				continue;
			}
			p.expect(T![']']);
			break;
		}
		m.complete(p, DESTRUCT_ARRAY)
	} else if p.at(T!['{']) {
		p.bump();
		let mut had_rest = false;
		loop {
			if p.at(T!['}']) {
				p.bump();
				break;
			} else if p.at(T![...]) {
				// let m_err = p.start_ranger();
				destruct_rest(p);
				// if had_rest {
				// 	p.custom_error(m_err.finish(p), "only one rest can be present in object");
				// }
				had_rest = true;
			} else {
				if had_rest {
					p.error_with_no_skip();
				}
				destruct_object_field(p);
			}
			if p.at(T![,]) {
				p.bump();
				continue;
			}
			p.expect(T!['}']);
			break;
		}
		m.complete(p, DESTRUCT_OBJECT)
	} else if p.at(IDENT) {
		name(p);
		m.complete(p, DESTRUCT_FULL)
	} else {
		m.forget(p);
		p.error_with_recovery_set(TS![; , '}', '(', :])
	}
}
fn bind(p: &mut Parser) {
	let m = p.start();
	if p.at(IDENT) && p.nth_at(1, T!['(']) {
		name(p);
		params_desc(p);
		p.expect(T![=]);
		expr(p);
		m.complete(p, BIND_FUNCTION)
	} else if p.at(IDENT) && p.nth_at(1, T![=]) && p.nth_at(2, T![function]) {
		name(p);
		p.expect(T![=]);
		p.expect(T![function]);
		params_desc(p);
		expr(p);
		m.complete(p, BIND_FUNCTION)
	} else {
		destruct(p);
		p.expect(T![=]);
		expr(p);
		m.complete(p, BIND_DESTRUCT)
	};
}
fn text(p: &mut Parser) {
	assert!(Text::can_cast(p.current()));
	p.bump();
}
fn number(p: &mut Parser) {
	assert!(Number::can_cast(p.current()));
	p.bump();
}
fn literal(p: &mut Parser) {
	assert!(Literal::can_cast(p.current()));
	p.bump();
}
fn lhs_basic(p: &mut Parser) -> Result<CompletedMarker, CompletedMarker> {
	let _e = p.expected_syntax_name("expression");
	Ok(if Literal::can_cast(p.current()) {
		let m = p.start();
		literal(p);
		m.complete(p, EXPR_LITERAL)
	} else if Text::can_cast(p.current()) {
		let m = p.start();
		text(p);
		m.complete(p, EXPR_STRING)
	} else if Number::can_cast(p.current()) {
		let m = p.start();
		number(p);
		m.complete(p, EXPR_NUMBER)
	} else if p.at(IDENT) {
		let m = p.start();
		name(p);
		m.complete(p, EXPR_VAR)
	} else if p.at(T![if]) {
		let m = p.start();
		p.bump();
		expr(p);
		p.expect(T![then]);
		expr(p).wrap(p, TRUE_EXPR, true);
		if p.at(T![else]) {
			p.bump();
			expr(p).wrap(p, FALSE_EXPR, true);
		}
		m.complete(p, EXPR_IF_THEN_ELSE)
	} else if p.at(T!['[']) {
		array(p)
	} else if p.at(T!['{']) {
		object(p)
	} else if p.at(T![function]) {
		let m = p.start();
		p.bump();
		params_desc(p);
		expr(p);
		m.complete(p, EXPR_FUNCTION)
	} else if p.at(T![error]) {
		let m = p.start();
		p.bump();
		expr(p);
		m.complete(p, EXPR_ERROR)
	} else if p.at(T![import]) || p.at(T![importstr]) || p.at(T![importbin]) {
		let m = p.start();
		p.bump();
		if Text::can_cast(p.current()) {
			text(p);
		} else {
			p.error_with_no_skip();
		}
		m.complete(p, EXPR_IMPORT)
	} else if let Some(op) = UnaryOperatorKind::cast(p.current()) {
		let ((), right_binding_power) = op.binding_power();

		let m = p.start();
		p.bump();
		let _ = expr_binding_power(p, right_binding_power).map(|v| v.precede(p).complete(p, EXPR));
		m.complete(p, EXPR_UNARY)
	} else if p.at(T!['(']) {
		let m = p.start();
		p.bump();
		expr(p);
		p.expect(T![')']);
		m.complete(p, EXPR_PARENED)
	} else {
		return Err(p.error_with_no_skip());
	})
}
