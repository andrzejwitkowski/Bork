use bork::*;
use lalrpop_util::ParseError;

#[test]
fn empty_input_parses() {
    assert!(parse("").is_ok());
}

#[test]
fn rejects_struct_declarations() {
    assert!(parse("struct Point(val x: i32)\nfun main() {}").is_err());
}

#[test]
fn parses_mvp_sample() {
    let prog = parse(MVP_SAMPLE).expect("sample should parse");
    assert_eq!(prog.functions.len(), 2);
    assert_eq!(prog.functions[0].name, "action");
    assert_eq!(prog.functions[1].name, "main");
    assert_eq!(
        prog.functions[1].return_type,
        Type::Primitive {
            name: "unit".into(),
            nullable: false,
        }
    );
    assert_eq!(
        prog.functions[0].return_type,
        Type::Primitive {
            name: "i32".into(),
            nullable: false,
        }
    );
    assert!(matches!(prog.functions[0].params[2].ty, Type::Func { .. }));
    assert!(matches!(prog.functions[1].body.stmts[2], Stmt::For { .. }));
}

#[test]
fn index_assign_is_assign_and_bare_index_is_expr() {
    let prog = parse("fun main() {\n    a[i] = 1\n    a[i]\n}").expect("parse");
    let stmts = &prog.functions[0].body.stmts;
    assert!(matches!(
        &stmts[0],
        Stmt::Assign {
            target: AssignTarget::Index { name, .. },
            ..
        } if name == "a"
    ));
    assert!(matches!(stmts[1], Stmt::Expr(Expr::Index { .. })));
}

#[test]
fn parses_val_var_function_params() {
    let prog = parse("fun bump(buf: &[i32; 2]) { buf[0] = 1 }").expect("parse");
    assert!(matches!(
        prog.functions[0].params[0].ty,
        Type::Ref { .. }
    ));

    let prog = parse("fun f(val x: Int, var y: String): Int { return x }").expect("parse");
    assert_eq!(prog.functions[0].params[0].kind, BindingKind::Val);
    assert_eq!(prog.functions[0].params[1].kind, BindingKind::Var);
}

#[test]
fn parses_class_with_arena_ref_fields_and_field_assignment() {
    let prog = parse(
        r#"class Node {
    name: String
    next: ArenaRef<Node>
}

fun link(a: Node, b: Node) {
    a.next = Some(b)
}"#,
    )
    .expect("class and managed reference syntax should parse");

    assert_eq!(prog.classes.len(), 1);
    assert_eq!(prog.classes[0].name, "Node");
    assert!(matches!(
        &prog.classes[0].fields[1].ty,
        Type::ArenaRef { inner }
            if matches!(inner.as_ref(), Type::Named { name, nullable: false, .. } if name == "Node")
    ));
    assert!(matches!(
        &prog.functions[0].body.stmts[0],
        Stmt::Assign {
            target: AssignTarget::Field { name, .. },
            value: Expr::Some { .. },
        } if name == "next"
    ));
}

#[test]
fn parses_if_val_and_exhaustive_when() {
    let prog = parse(
        r#"fun use(ref: ArenaRef<String>) {
    if val value = ref { value } else { None }
    when ref {
        Some(value) => { value }
        None => { None }
    }
}"#,
    )
    .expect("presence syntax should parse");

    assert!(matches!(
        &prog.functions[0].body.stmts[0],
        Stmt::Expr(Expr::IfVal { bindings, .. }) if bindings.head.name.name == "value"
    ));
    // `when` desugars to the same `if val` shape.
    assert!(matches!(
        &prog.functions[0].body.stmts[1],
        Stmt::Expr(Expr::IfVal { bindings, else_block: Some(_), .. }) if bindings.head.name.name == "value"
    ));
}

#[test]
fn bare_param_defaults_to_val() {
    let prog = parse("fun f(x: Int): Int { return x }").expect("parse");
    assert_eq!(prog.functions[0].params[0].kind, BindingKind::Val);
}

#[test]
fn parses_move_expression_in_var_decl() {
    let prog = parse(
        r#"fun main() {
    var s: String = "hi"
    var x = move s
}"#,
    )
    .expect("parse");
    let Stmt::VarDecl { value, .. } = &prog.functions[0].body.stmts[1] else {
        panic!("expected second var decl");
    };
    assert!(matches!(value, Expr::Move { name, .. } if name == "s"));
}

#[test]
fn parses_move_expression_as_call_arg() {
    let prog = parse(
        r#"fun sink(var s: String): Int { return 0 }
fun main() {
    var s: String = "hi"
    sink(move s)
}"#,
    )
    .expect("parse");
    let Stmt::Expr(Expr::Call { args, .. }) = &prog.functions[1].body.stmts[1] else {
        panic!("expected call");
    };
    assert!(matches!(&args[0], Expr::Move { name, .. } if name == "s"));
}

#[test]
fn function_param_names_have_spans() {
    let src = "fun add(x: Int, y: Int): Int { return x + y }";
    let prog = parse(src).expect("parse");
    let x = &prog.functions[0].params[0].name;
    assert_eq!(x.name, "x");
    assert!(x.span.end > x.span.start, "{:?}", x.span);
    assert_eq!(&src[x.span.start..x.span.end], "x");
}

#[test]
fn same_line_statements_require_a_separator() {
    assert!(parse("fun main(): Unit { val x = 1 var y = 2 }").is_err());
}

#[test]
fn parses_final_expression_after_declaration() {
    let prog = parse("fun main() { val x = 1\n x }")
        .expect("newline should separate declaration and final expression");

    assert!(matches!(
        prog.functions[0].body.stmts.as_slice(),
        [Stmt::VarDecl { .. }, Stmt::Expr(Expr::Ident { name, .. })] if name == "x"
    ));
}

#[test]
fn parses_return_after_declaration() {
    let prog = parse("fun main() { val x = 1\n return x }")
        .expect("newline should separate declaration and return");

    assert!(matches!(
        prog.functions[0].body.stmts.as_slice(),
        [Stmt::VarDecl { .. }, Stmt::Return(Some(Expr::Ident { name, .. }))] if name == "x"
    ));
}

#[test]
fn parses_else_on_following_line() {
    parse("fun main() { if (c) { a }\n else { b } }")
        .expect("else may follow the if block on the next line");
}

#[test]
fn parses_else_if_desugars_to_nested_if() {
    let prog = parse("fun main() { if (a) { 1 } else if (b) { 2 } else { 3 } }")
        .expect("else if should parse");
    let Stmt::Expr(Expr::If {
        else_block: Some(else_block),
        ..
    }) = &prog.functions[0].body.stmts[0]
    else {
        panic!("expected outer if");
    };
    assert!(matches!(
        else_block.stmts.as_slice(),
        [Stmt::Expr(Expr::If {
            else_block: Some(_),
            ..
        })]
    ));
}

#[test]
fn parses_else_if_on_following_line() {
    parse("fun main() { if (a) { 1 }\n else if (b) { 2 } }")
        .expect("else if may follow the if block on the next line");
}

#[test]
fn parses_class_decl_and_constructor() {
    let prog = parse("class Point {\n x: i32\n y: i32\n}\nfun main(): i32 { return Point(1, 2).x }")
        .expect("class and constructor should parse");
    assert_eq!(prog.classes.len(), 1);
    assert_eq!(prog.classes[0].name, "Point");
    assert_eq!(prog.classes[0].fields.len(), 2);
    assert!(matches!(
        &prog.functions[0].body.stmts[0],
        Stmt::Return(Some(Expr::Field {
            receiver,
            name,
            ..
        })) if name == "x" && matches!(receiver.as_ref(), Expr::Call { callee, args, .. } if matches!(callee.as_ref(), Expr::Ident { name, .. } if name == "Point") && args.len() == 2)
    ));
}

#[test]
fn parses_class_field_assign() {
    let prog = parse("class Point { x: i32 }\nfun main() { val p = Point(1)\n p.x = 2 }")
        .expect("field assign should parse");
    assert_eq!(prog.classes[0].fields[0].name.name, "x");
    assert!(matches!(
        &prog.functions[0].body.stmts[1],
        Stmt::Assign {
            target: AssignTarget::Field { name, .. },
            ..
        } if name == "x"
    ));
}

#[test]
fn standalone_comment_between_statements_is_part_of_the_separator() {
    let prog = parse("fun main() {\n val x = 1\n // explanation\n val y = 2\n}")
        .expect("a standalone comment should not create an extra separator");

    assert_eq!(prog.functions[0].body.stmts.len(), 2);
}

#[test]
fn standalone_comment_between_functions_is_part_of_the_separator() {
    let prog = parse("fun first() {}\n// next function\nfun second() {}")
        .expect("a standalone comment should separate functions");

    assert_eq!(prog.functions.len(), 2);
}

#[test]
fn standalone_comment_between_then_block_and_else_parses() {
    parse("fun main() { if (c) { a }\n // alternate\n else { b } }")
        .expect("comments may appear between a then block and else");
}

#[test]
fn parses_newlines_inside_parentheses() {
    parse(
        "fun apply(\n f: (Int,\n Int) -> Int,\n x: Int\n) {\n\
         val y = f(\n x,\n x\n)\n\
         if (\n y >\n x\n) { y } else { x }\n\
         for (\n i\n in\n 0..\n y\n) { i }\n}",
    )
    .expect("newlines inside parentheses should be insignificant");
}

#[test]
fn newlines_in_blocks_nested_inside_parentheses_still_end_statements() {
    let prog = parse("fun main() { f(if (c) {\n val x = 1\n x\n} else { 0 }) }")
        .expect("a block nested in call arguments keeps statement newlines");

    let Stmt::Expr(Expr::Call { args, .. }) = &prog.functions[0].body.stmts[0] else {
        panic!("body should contain a call");
    };
    let Expr::If { then_block, .. } = &args[0] else {
        panic!("call argument should be an if expression");
    };
    assert_eq!(then_block.stmts.len(), 2);
}

#[test]
fn multiline_parenthesized_syntax_error_preserves_parse_error_location() {
    let source = "fun main() {\n val x = (1 +\n)\n}";
    let expected_location = source
        .rfind(')')
        .expect("test source has a closing parenthesis");

    match parse(source).expect_err("incomplete addition should fail") {
        ParseError::InvalidToken { location } => assert_eq!(location, expected_location),
        ParseError::UnrecognizedToken {
            token: (start, _, _),
            ..
        } => assert_eq!(start, expected_location),
        other => panic!("expected a located lexer/parser error, got {other:?}"),
    }
}

#[test]
fn newline_before_call_parenthesis_ends_statement() {
    let prog = parse("fun main() { val x = f\n (y) }")
        .expect("parenthesized expression should start the next statement");

    assert!(matches!(
        prog.functions[0].body.stmts.as_slice(),
        [Stmt::VarDecl { value: Expr::Ident { name, .. }, .. }, Stmt::Expr(Expr::Ident { name: y, .. })]
            if name == "f" && y == "y"
    ));
}

#[test]
fn nullable_function_return_belongs_to_return_type() {
    let prog = parse("fun f(): () -> Int? { return 1 }")
        .expect("nullable function return type should parse");

    assert_eq!(
        prog.functions[0].return_type,
        Type::Func {
            kind: bork::ty::ClosureKind::Fn,
            params: vec![],
            ret: Box::new(Type::Primitive {
                name: "i32".into(),
                nullable: true,
            }),
            nullable: false,
        }
    );
}

#[test]
fn nullable_function_type_as_param() {
    let prog = parse("fun f(x: ((Int) -> Int)?): Int { return 1 }")
        .expect("nullable function type param should parse");

    assert_eq!(
        prog.functions[0].params[0].ty,
        Type::Func {
            kind: bork::ty::ClosureKind::Fn,
            params: vec![Type::Primitive {
                name: "i32".into(),
                nullable: false,
            }],
            ret: Box::new(Type::Primitive {
                name: "i32".into(),
                nullable: false,
            }),
            nullable: true,
        }
    );
}

#[test]
fn nullable_function_type_allows_space_before_question_mark() {
    let prog = parse("fun f(x: ((Int) -> Int) ?): Int { return 1 }")
        .expect("whitespace before function nullability should be insignificant");

    assert!(matches!(
        prog.functions[0].params[0].ty,
        Type::Func { nullable: true, .. }
    ));
}

#[test]
fn nullable_function_types_compose_in_lists_and_returns() {
    let prog = parse("fun f(x: (((Int) -> Int) ?, Int) -> ((Int) -> Int) ?): Int { return 1 }")
        .expect("nullable function types should compose recursively");

    let Type::Func { params, ret, .. } = &prog.functions[0].params[0].ty else {
        panic!("outer parameter type should be a function");
    };
    assert!(matches!(params[0], Type::Func { nullable: true, .. }));
    assert!(matches!(ret.as_ref(), Type::Func { nullable: true, .. }));
}

#[test]
fn nullable_parenthesized_named_type_is_a_parse_error_not_a_panic() {
    assert!(parse("fun f(x: (Int)?): Int { return 1 }").is_err());
}

#[test]
fn multiplication_binds_tighter_than_addition() {
    let prog = parse("fun main() { 1 + 2 * 3 }").expect("expression should parse");

    assert!(matches!(
        &prog.functions[0].body.stmts[0],
        Stmt::Expr(Expr::Binary {
            op: BinOp::Add,
            lhs,
            rhs,
            ..
        }) if matches!(lhs.as_ref(), Expr::Int(1))
            && matches!(
                rhs.as_ref(),
                Expr::Binary {
                    op: BinOp::Mul,
                    lhs,
                    rhs,
                    ..
                } if matches!(lhs.as_ref(), Expr::Int(2))
                    && matches!(rhs.as_ref(), Expr::Int(3))
            )
    ));
}

#[test]
fn nested_bare_blocks_are_not_flattened() {
    let prog = parse("fun main() {{{{ }}}}").expect("nested blocks should parse");
    let mut stmts = prog.functions[0].body.stmts.as_slice();

    for _ in 0..3 {
        let [Stmt::Block(block)] = stmts else {
            panic!("each brace pair should produce one nested block");
        };
        stmts = &block.stmts;
    }
    assert!(stmts.is_empty());
}

#[test]
fn oversized_integer_literal_is_parse_error_not_panic() {
    let too_large = i64::MAX as u128 + 1;
    assert!(parse(&format!("fun main() {{ return {too_large} }}")).is_err());
}

#[test]
fn if_without_else_parses_in_value_position() {
    parse("fun f() { val x = if (c) { 1 } }").expect("if without else is a value expression");
}

#[test]
fn parses_process_user_sample() {
    let prog = parse(PROCESS_USER_SAMPLE).expect("processUser sample should parse");
    let f = &prog.functions[0];
    assert_eq!(f.name, "processUser");
    assert_eq!(
        f.params[0].ty,
        Type::Named {
            name: "String".into(),
            args: vec![],
            nullable: true,
        }
    );
    assert_eq!(
        f.params[1].ty,
        Type::Primitive {
            name: "i32".into(),
            nullable: false,
        }
    );
    assert_eq!(
        f.return_type,
        Type::Primitive {
            name: "i32".into(),
            nullable: false,
        }
    );

    assert!(matches!(
        &f.body.stmts[0],
        Stmt::VarDecl {
            ty: Some(Type::Named { name, nullable: false, .. }),
            value: Expr::Binary {
                op: BinOp::Elvis,
                rhs,
                ..
            },
            ..
        } if name == "String" && matches!(rhs.as_ref(), Expr::Str(s) if s == "Guest")
    ));

    let Stmt::Block(inner) = &f.body.stmts[2] else {
        panic!("expected bare block");
    };
    assert!(matches!(
        &inner.stmts[0],
        Stmt::VarDecl {
            ty: Some(Type::Named { name, nullable: true, .. }),
            value: Expr::Some { .. },
            ..
        } if name == "String"
    ));
    assert!(matches!(
        &inner.stmts[1],
        Stmt::VarDecl {
            value: Expr::None { .. },
            ..
        }
    ));
    assert!(matches!(
        &inner.stmts[2],
        Stmt::VarDecl {
            name,
            value: Expr::Binary {
                op: BinOp::Elvis,
                lhs,
                ..
            },
            ..
        } if name == "verifiedLength" && matches!(
            lhs.as_ref(),
            Expr::Field { name, safe: true, .. } if name == "length"
        )
    ));
    assert!(matches!(
        &inner.stmts[3],
        Stmt::Expr(Expr::If {
            else_block: None,
            cond,
            ..
        }) if matches!(
            cond.as_ref(),
            Expr::Binary {
                op: BinOp::Gt,
                lhs,
                ..
            } if matches!(
                lhs.as_ref(),
                Expr::Ident { name, .. } if name == "verifiedLength"
            )
        )
    ));
}

#[test]
fn parses_move_block_with_captures() {
    let prog = parse(
        r#"
fun main() {
    val a = 1
    val b = 2
    move (a, b) {
        return a
    }
}
"#,
    )
    .expect("move block should parse");
    assert!(matches!(
        &prog.functions[0].body.stmts[2],
        Stmt::MoveBlock {
            captures: Some(captures),
            ..
        } if captures.iter().map(|c| c.name.as_str()).eq(["a", "b"])
    ));
}

#[test]
fn parses_trailing_move_closure() {
    let prog = parse(
        r#"
fun action(block: (Int) -> Int): Int {
    return block(1)
}

fun main() {
    val acc = 0
    action() move (acc) { x ->
        acc + x
    }
}
"#,
    )
    .expect("trailing move should parse");
    let Stmt::Expr(Expr::Call { args, .. }) = &prog.functions[1].body.stmts[1] else {
        panic!("expected call");
    };
    let Some(Expr::Closure(c)) = args.last() else {
        panic!("expected call with trailing");
    };
    assert!(c.is_move);
    assert_eq!(
        c.captures
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["acc"]
    );
    assert_eq!(
        c.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        vec!["x"]
    );
}

#[test]
fn parses_trailing_move_without_capture_list() {
    let prog = parse(
        r#"
fun action(block: () -> Int): Int {
    return block()
}

fun main() {
    val acc = 0
    action() move {
        acc
    }
}
"#,
    )
    .expect("move bare trailing should parse");
    let Stmt::Expr(Expr::Call { args, .. }) = &prog.functions[1].body.stmts[1] else {
        panic!("expected call");
    };
    let Some(Expr::Closure(c)) = args.last() else {
        panic!("expected call");
    };
    assert!(c.is_move);
    assert!(c.captures.is_none());
}

#[test]
fn parses_move_with_explicit_empty_captures() {
    let prog = parse(
        r#"
fun main() {
    val s = "hi"
    move () {
        return 1
    }
}
"#,
    )
    .expect("explicit empty move captures should parse");
    assert!(matches!(
        &prog.functions[0].body.stmts[1],
        Stmt::MoveBlock {
            captures: Some(captures),
            ..
        } if captures.is_empty()
    ));
}

#[test]
fn parses_bool_literals() {
    let prog = parse("fun main() {\n    val b: bool = true\n    val c = false\n}").expect("parse");
    let Stmt::VarDecl { value, .. } = &prog.functions[0].body.stmts[0] else {
        panic!("expected val decl");
    };
    assert!(matches!(value, Expr::Bool(true)));
    let Stmt::VarDecl { value, .. } = &prog.functions[0].body.stmts[1] else {
        panic!("expected val decl");
    };
    assert!(matches!(value, Expr::Bool(false)));
}

#[test]
fn parses_logical_and_or_and_not() {
    let prog = parse(
        r#"
fun main(): i32 {
    if (a && b || !c) { return 1 }
    return 0
}
"#,
    )
    .expect("logical ops should parse");
    let Stmt::Expr(Expr::If { cond, .. }) = &prog.functions[0].body.stmts[0] else {
        panic!("expected if");
    };
    assert!(matches!(
        cond.as_ref(),
        Expr::Binary {
            op: BinOp::Or,
            lhs,
            ..
        } if matches!(lhs.as_ref(), Expr::Binary { op: BinOp::And, .. })
    ));
}

#[test]
fn parses_while_break_continue() {
    let prog = parse(
        r#"
fun main() {
    while (true) {
        break
        continue
    }
}
"#,
    )
    .expect("while/break/continue should parse");
    let Stmt::While { body, .. } = &prog.functions[0].body.stmts[0] else {
        panic!("expected while");
    };
    assert!(matches!(&body.stmts[0], Stmt::Break { .. }));
    assert!(matches!(&body.stmts[1], Stmt::Continue { .. }));
}

#[test]
fn parses_chained_if_val_headers() {
    for header in [
        "(a = ref)",
        "(a = ref, b = a.next)",
        "(a = ref, b = a.next, c = b.next, d = c.next, e = d.next,)",
        "(\n a = ref, // first\n\n b = fetch((a.next)),\n)",
        "(a = if (true) { ref } else { other }, b = a.next)",
        "(a = fetch() { -> ref }, b = a.next)",
    ] {
        let source = format!("fun main() {{ if val {header} {{ a }} else {{ 0 }} }}");
        assert!(parse(&source).is_ok(), "{source}");
    }
}

#[test]
fn rejects_malformed_chained_if_val_headers() {
    for header in [
        "()",
        "(a = ref b = ref)",
        "(a ref)",
        "(a =)",
        "(a = ref,,)",
        "(var a = ref)",
        "(a: T = ref)",
        "a = ref,",
    ] {
        assert!(
            parse(&format!("fun main() {{ if val {header} {{}} }}")).is_err(),
            "{header}"
        );
    }
}

#[test]
fn chained_header_spans_refer_to_original_multiline_source() {
    let source = "fun main() { if val (\n first = source, // comment\n second = first.next,\n) {}\n// after body\nelse {} }";
    let parsed = parse(source).expect("parse");
    let Stmt::Expr(Expr::IfVal {
        bindings,
        else_block,
        ..
    }) = &parsed.functions[0].body.stmts[0]
    else {
        panic!("if val")
    };
    assert!(else_block.is_some());
    for (binding, name, value) in [
        (&*bindings.head, "first", "source"),
        (&bindings.tail[0], "second", "first.next"),
    ] {
        assert_eq!(
            &source[binding.name.span.start..binding.name.span.end],
            name
        );
        assert_eq!(
            &source[binding.value_span.start..binding.value_span.end],
            value
        );
    }
}

#[test]
fn parses_class_with_interleaved_fields_and_methods() {
    let src = "class Point {\n    x: i32\n    fun sum(): i32 {\n        return x + this.y\n    }\n    y: i32\n}\nfun main() {}";
    let prog = parse(src).expect("class with methods parses");
    let class = &prog.classes[0];
    assert_eq!(class.fields.len(), 2);
    assert_eq!(class.fields[1].name.name, "y");
    assert_eq!(class.methods.len(), 1);
    assert_eq!(class.methods[0].name, "sum");
    let span = class.methods[0].name_span;
    assert_eq!(&src[span.start..span.end], "sum");
    assert_eq!(prog.functions.len(), 1, "methods are not top-level functions");
}

#[test]
fn this_parses_as_identifier_expression() {
    let src = "class P {\n    x: i32\n    fun get(): i32 {\n        return this.x\n    }\n}";
    let prog = parse(src).expect("parses");
    let Stmt::Return(Some(Expr::Field { receiver, .. })) = &prog.classes[0].methods[0].body.stmts[0] else {
        panic!("expected return this.x");
    };
    assert!(matches!(receiver.as_ref(), Expr::Ident { name, .. } if name == "this"));
}

#[test]
fn move_this_parses() {
    let src = "class P {\n    fun f() {\n        val q = move this\n    }\n}";
    assert!(parse(src).is_ok());
}

#[test]
fn this_cannot_be_declared() {
    assert!(parse("fun main() {\n    val this = 1\n}").is_err());
    assert!(parse("fun f(this: i32) {}").is_err());
    assert!(parse("class P { this: i32 }").is_err());
}

#[test]
fn parses_global_constants_among_items() {
    let program = parse("const PORT: i32 = 8080\nfun main() {}\nconst NAME: String = \"a\"\n").unwrap();
    assert_eq!(program.constants.len(), 2);
    assert_eq!(program.constants[0].name.name, "PORT");
    assert_eq!(program.constants[0].value, Expr::Int(8080));
    assert_eq!(program.constants[1].value, Expr::Str("a".into()));
    assert_eq!(program.functions.len(), 1);
}

/// Keep in sync with "Reserved words" in docs/language.md.
const RESERVED: [&str; 21] = [
    "break", "class", "const", "continue", "else", "false", "for", "fun", "if", "in", "move",
    "promote", "ArenaRef", "Ref", "return", "this", "true", "val", "var", "when", "while",
];

#[test]
fn reserved_words_cannot_be_binding_names() {
    for word in RESERVED {
        let source = format!("fun main() {{ val {word}: i32 = 1 }}");
        assert!(parse(&source).is_err(), "`{word}` parsed as a binding name");
    }
}

#[test]
fn near_misses_of_reserved_words_are_identifiers() {
    for word in ["vec", "constant", "Vector", "Reference", "valid"] {
        let source = format!("fun main() {{ val {word}: i32 = 1 }}");
        assert!(parse(&source).is_ok(), "`{word}` should be an identifier");
    }
}

#[test]
fn const_requires_type_and_is_a_keyword() {
    assert!(parse("const PORT = 1\n").is_err());
    assert!(parse("fun main() { val const: i32 = 1 }").is_err());
}

fn ret_ty(src: &str) -> Type {
    parse(src).expect("parses").functions[0].return_type.clone()
}

fn named(name: &str, args: Vec<Type>) -> Type {
    Type::Named { name: name.into(), args, nullable: false }
}

#[test]
fn generic_function_and_class_declarations() {
    let p = parse("fun f<T>(x: T): T { return x }\nfun g<A, B>(a: A) {}\nclass Box<T> {\n    v: T\n    fun get(): T { return v }\n}\n").unwrap();
    let names = |g: &[TypeParam]| g.iter().map(|t| t.name.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&p.functions[0].generics), ["T"]);
    assert_eq!(names(&p.functions[1].generics), ["A", "B"]);
    assert_eq!(names(&p.classes[0].generics), ["T"]);
    assert!(p.classes[0].methods[0].generics.is_empty());
    assert_eq!(p.functions[0].return_type, named("T", vec![]));
}

#[test]
fn type_arguments_in_type_position() {
    assert_eq!(ret_ty("fun f(): Box<i32> {}"), named("Box", vec![Type::from_ident("i32", false)]));
    assert_eq!(
        ret_ty("fun f(): Pair<A, Box<B>>? {}"),
        named("Pair", vec![named("A", vec![]), named("Box", vec![named("B", vec![])])]).with_nullable(true)
    );
}

#[test]
fn generic_types_round_trip_through_display() {
    for text in ["Box<i32>", "Pair<A, Box<B>>", "Box<i32>?", "Box<[i32; 2]>", "Vec<Box<i32>>"] {
        let ty = ret_ty(&format!("fun f(): {text} {{}}"));
        assert_eq!(ty.to_string(), text);
        assert_eq!(ret_ty(&format!("fun f(): {ty} {{}}")), ty);
    }
}

#[test]
fn turbofish_call_carries_type_arguments() {
    let p = parse("fun main() {\n    f::<i32>(1)\n    Box::<i32>(2)\n}\n").unwrap();
    for stmt in &p.functions[0].body.stmts {
        assert!(matches!(stmt, Stmt::Expr(Expr::Call { type_args, args, .. }) if type_args.len() == 1 && args.len() == 1));
    }
}

#[test]
fn angle_brackets_in_expressions_stay_comparisons() {
    for src in ["val x = a < b > (c)", "val x = f(a < b, c > (d))", "val x = Box<i32>(1)"] {
        let p = parse(&format!("fun main() {{\n    {src}\n}}\n")).unwrap();
        let text = format!("{:?}", p.functions[0].body.stmts[0]);
        assert!(text.contains("Binary"), "{src}: {text}");
        assert!(!text.contains("type_args: [Primitive") && !text.contains("type_args: [Named"), "{src}");
    }
}

#[test]
fn malformed_generic_lists_are_rejected() {
    for src in ["fun f<>() {}", "fun f<T,>() {}", "class C<> {\n}\n", "fun f(): Box<> {}", "fun main() { f::<>(1) }"] {
        assert!(parse(src).is_err(), "{src}");
    }
}

#[test]
fn vec_and_ref_types_parse_as_before() {
    assert_eq!(ret_ty("fun f(): Vec<Vec<i32>> {}").to_string(), "Vec<Vec<i32>>");
    assert!(matches!(ret_ty("fun f(): ArenaRef<Node> {}"), Type::ArenaRef { .. }));
    assert!(matches!(ret_ty("fun f(): Ref<Node> {}"), Type::AdapRef { .. }));
}

#[test]
fn parses_enum_with_unit_and_payload_variants() {
    let prog = parse("enum Shape { Circle(r: f64), Rect(w: f64, h: f64), Empty }\nfun main() {}").expect("parse");
    let shape = &prog.enums[0];
    assert_eq!(shape.name.name, "Shape");
    let names: Vec<_> = shape.variants.iter().map(|v| v.name.name.as_str()).collect();
    assert_eq!(names, ["Circle", "Rect", "Empty"]);
    assert_eq!(shape.variants[1].fields.len(), 2);
    assert!(shape.variants[2].fields.is_empty());
}

#[test]
fn parses_generic_enum_over_newlines_with_trailing_comma() {
    let src = "enum Tree<T> {\n    Leaf,\n    Node(l: ArenaRef<Tree<T>>, v: T),\n}\nfun main() {}";
    let prog = parse(src).expect("parse");
    assert_eq!(prog.enums[0].generics.len(), 1);
    assert_eq!(prog.enums[0].variants.len(), 2);
    assert!(parse("enum Tree<T> {\n    Leaf\n    Node(v: T)\n}\nfun main() {}").is_ok());
}

#[test]
fn parses_empty_enum_and_rejects_malformed_ones() {
    assert!(parse("enum E {}").is_ok());
    assert!(parse("enum { A }").is_err());
    assert!(parse("enum E { A(x) }").is_err());
    assert!(parse("enum E { A B }").is_err());
}

#[test]
fn enum_name_clashes_are_reported() {
    let errors = |src: &str| frontend::check(src).diagnostics.len();
    assert_eq!(errors("class Foo {}\nenum Foo { A }\nfun main() {}"), 1);
    assert_eq!(errors("enum E { A }\nenum E { A }\nfun main() {}"), 1);
    assert_eq!(errors("enum E { A, A }\nfun main() {}"), 1);
    assert_eq!(errors("enum E { A }\nconst E: i32 = 1\nfun main() {}"), 1);
    assert_eq!(errors("enum String { A }\nfun main() {}"), 1);
}

#[test]
fn parses_associated_types_and_equality_bounds() {
    let src = "trait C {\n    type Item\n    fun get(): Self::Item\n}\nclass B {\n    v: i32\n}\nimpl C for B {\n    type Item = i32\n    fun get(): i32 { return 1 }\n}\nfun f<T: C<Item = i32>>(c: &T): T::Item {\n    return c.get()\n}\nfun main() {}\n";
    let prog = parse(src).expect("parses");
    assert_eq!(prog.traits[0].assoc_types[0].name, "Item");
    assert_eq!(prog.impls[0].assoc_types[0].0.name, "Item");
    let bound = &prog.functions[0].generics[0].bounds[0];
    assert_eq!((bound.args.len(), bound.bindings.len()), (0, 1));
    assert_eq!(prog.functions[0].return_type.to_string(), "T::Item");
}

#[test]
fn parses_traits_and_impls() {
    let src = "trait Shape {\n    fun area(): f64\n    fun scale<T>(k: T, j: i32): T\n}\nclass Circle {\n    r: f64\n}\nimpl Shape for Circle {\n    fun area(): f64 { return 1.0 }\n    fun scale<T>(k: T, j: i32): T { return k }\n}\nimpl<T> Show<i32> for Box<T> {\n}\ntrait Empty {}\nfun main() {}\n";
    let prog = parse(src).expect("parses");
    assert_eq!(prog.traits.len(), 2);
    assert_eq!(prog.traits[0].name.name, "Shape");
    assert_eq!(prog.traits[0].methods.len(), 2);
    assert_eq!(prog.traits[0].methods[1].generics.len(), 1);
    assert_eq!(prog.traits[0].methods[1].params.len(), 2);
    assert_eq!(prog.impls.len(), 2);
    assert_eq!(prog.impls[0].trait_name.name, "Shape");
    assert_eq!(prog.impls[0].methods.len(), 2);
    assert_eq!(prog.impls[1].generics.len(), 1);
    assert_eq!(prog.impls[1].trait_args.len(), 1);
    assert_eq!(prog.classes.len(), 1);
}

#[test]
fn rejects_trait_method_bodies_and_impl_without_for() {
    assert!(parse("trait T {\n    fun a() { }\n}\n").is_err());
    assert!(parse("impl T Circle {\n}\n").is_err());
}

#[test]
fn parses_bounds_and_where_clauses() {
    let src = "trait A {}\ntrait B<U> {}\nfun f<T: A + B<i32>, U>(t: T, u: U) where U: A, T: A {}\nimpl<T> A for Box<T> where T: A {}\nclass Box<T> {}\nfun main() {}\n";
    let prog = parse(src).expect("parses");
    let f = &prog.functions[0];
    assert_eq!(f.generics[0].bounds.len(), 3);
    assert_eq!(f.generics[0].bounds[1].args.len(), 1);
    assert_eq!(f.generics[1].bounds.len(), 1);
    assert_eq!(prog.impls[0].generics[0].bounds.len(), 1);
}

#[test]
fn rejects_where_clauses_on_foreign_parameters_and_empty_bounds() {
    assert!(parse("fun f<T>() where U: A {}\n").is_err());
    assert!(parse("fun f<T:>() {}\n").is_err());
    assert!(parse("fun f<T>() where T {}\n").is_err());
}

#[test]
fn parses_the_editable_borrow_in_types_and_expressions_and_prints_it_back() {
    let src = "fun bump(buf: &rw [i32; 2]) {\n    buf[0] = 1\n}\nfun main() {\n    var a: [i32; 2] = [1, 2]\n    bump(&rw a)\n    bump(&a)\n}";
    let prog = parse(src).expect("parse");
    assert!(matches!(&prog.functions[0].params[0].ty, Type::Ref { rw: true, .. }));
    assert_eq!(prog.functions[0].params[0].ty.to_string(), "&rw [i32; 2]");
    let calls = format!("{:?}", prog.functions[1].body.stmts);
    assert!(calls.contains("Borrow { rw: true }") && calls.contains("Borrow { rw: false }"), "{calls}");
    assert!(matches!(parse("fun f(b: &[i32; 2]) {}").unwrap().functions[0].params[0].ty, Type::Ref { rw: false, .. }));
}

#[test]
fn rw_is_a_reserved_word() {
    assert!(parse("fun main() {\n    val rw = 1\n}").is_err());
}

#[test]
fn postfix_question_desugars_to_a_match_on_result() {
    let program = bork::parse("fun f(): Result<i32, i32> {\n    val a = g()?\n    return Result.Ok(a)\n}\n").expect("parses");
    let dump = format!("{:?}", program.functions[0].body);
    assert!(dump.contains("Match") && dump.contains("?e"), "{dump}");
}

fn first_val_init(src: &str) -> Expr {
    let prog = parse(src).expect("should parse");
    match prog.functions[0].body.stmts.last().expect("a statement") {
        Stmt::VarDecl { value, .. } => value.clone(),
        other => panic!("expected val, got {other:?}"),
    }
}

#[test]
fn parses_closure_expression() {
    let Expr::Closure(c) = first_val_init("fun main() {\n    val f = { a, b -> a + b }\n}") else {
        panic!("expected closure expression");
    };
    assert!(!c.is_move);
    assert_eq!(c.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
}

#[test]
fn parses_move_closure_expression_without_params() {
    let Expr::Closure(c) = first_val_init("fun main() {\n    val n = 1\n    val f = move (n) { -> n }\n}")
    else {
        panic!("expected closure expression");
    };
    assert!(c.is_move && c.params.is_empty());
    assert_eq!(c.captures.as_ref().map(Vec::len), Some(1));
}

#[test]
fn parses_empty_closure_expression() {
    assert!(matches!(first_val_init("fun main() {\n    val f = { -> 1 }\n}"), Expr::Closure(_)));
}

#[test]
fn braces_without_arrow_stay_blocks() {
    for body in ["{ 1 }", "{ val y = 1 }"] {
        let src = format!("fun main() {{\n    {body}\n}}");
        let prog = parse(&src).expect("block should parse");
        assert!(
            matches!(&prog.functions[0].body.stmts[0], Stmt::Block(_)),
            "{body} must parse as a block, got {:?}",
            prog.functions[0].body.stmts[0]
        );
    }
}

#[test]
fn unsafe_is_rejected_in_user_source_not_a_parse_panic() {
    for src in ["unsafe fun f() {}\nfun main() {}", "fun main() { unsafe { } }"] {
        assert!(matches!(parse(src), Err(ParseError::User { error }) if error.contains("only allowed in the prelude")), "{src}");
    }
}

#[test]
fn parses_move_this_receiver_in_class_method() {
    let prog = parse("class B {\n    v: i32\n    fun eat(this: Self): i32 { return 1 }\n    fun eat2(this: Self, k: i32): i32 { return k }\n    fun peek(): i32 { return 1 }\n}\n").expect("parse");
    let m = &prog.classes[0].methods;
    assert!(m[0].receiver_move && m[0].params.is_empty());
    assert!(m[1].receiver_move && m[1].params.len() == 1);
    assert!(!m[2].receiver_move);
}

#[test]
fn parses_move_this_receiver_in_trait_method() {
    let prog = parse("trait C {\n    fun eat(this: Self): i32\n    fun peek(): i32\n}\n").expect("parse");
    assert!(prog.traits[0].methods[0].receiver_move);
    assert!(!prog.traits[0].methods[1].receiver_move);
}

#[test]
fn parses_move_this_receiver_in_impl_method() {
    let prog = parse("trait C {\n    fun eat(this: Self): i32\n}\nclass B {}\nimpl C for B {\n    fun eat(this: Self): i32 { return 1 }\n}\n").expect("parse");
    assert!(prog.impls[0].methods[0].receiver_move);
}

#[test]
fn rejects_move_this_in_free_function() {
    assert!(parse("fun f(this: Self): i32 { return 1 }").is_err());
}

#[test]
fn rejects_move_this_after_ordinary_param() {
    assert!(parse("class B {\n    fun f(k: i32, this: Self): i32 { return k }\n}\n").is_err());
}

#[test]
fn rejects_receiver_with_a_type_other_than_self() {
    assert!(parse("class B {\n    fun f(this: i32): i32 { return 1 }\n}\n").is_err());
}

#[test]
fn adaptive_ref_is_a_distinct_type_and_cannot_be_nullable_or_parenthesized() {
    let adaptive = ret_ty("fun f(): Ref<Node> {}");
    assert!(matches!(&adaptive, Type::AdapRef { inner } if **inner == named("Node", vec![])));
    assert_eq!(adaptive.to_string(), "Ref<Node>");
    assert_ne!(adaptive, ret_ty("fun f(): ArenaRef<Node> {}"));
    assert!(parse("fun f(): Ref<Node>? {}").is_err(), "`Ref<T>?` is not a type");
    assert!(parse("fun f(): (Ref<Node>)? {}").is_err());
}
