use oria_core::{
    Cursor, LexError, ParseError, parse, parse_from_str,
    syntax::{
        Attribute, AttributeArg, Attributed, BindingBody, BindingDefinition, Body, ContractRef,
        Expr, Identifier, Lambda, Module, ModuleItem, NameReference, NamedType, Parameter,
        QualifiedName, Tag, TagArgument, Type, TypeArgument, TypeMember, TypeParameter,
    },
};
use std::io::{BufReader, ErrorKind};

fn plain<T>(item: T) -> Attributed<T> {
    Attributed {
        attributes: vec![],
        item,
    }
}

struct Source<'a>(&'a str);

impl Source<'_> {
    fn cursor(&self, offset: usize) -> Cursor {
        Cursor::default().advanced(self.0[..offset].chars())
    }

    fn id(&self, offset: usize, name: &str) -> Identifier {
        Identifier::new(name)
            .unwrap()
            .with_cursor(self.cursor(offset))
    }

    fn name(&self, offset: usize, name: &str) -> Expr {
        Expr::Name(reference(self.id(offset, name)))
    }

    fn assert_items(&self, items: Vec<ModuleItem>) {
        self.assert_module(Module {
            items: items.into_iter().map(plain).collect(),
        });
    }

    fn assert_module(&self, expected: Module) {
        assert_eq!(parse_from_str(self.0).unwrap(), expected);
        let reader = BufReader::with_capacity(1, self.0.as_bytes());
        assert_eq!(parse(reader).unwrap(), expected);
    }

    fn qualified_name(&self, offset: usize, spelling: &str) -> QualifiedName {
        let mut parts = spelling.split('.');
        let head = parts.next().unwrap();
        let mut next = offset + head.len() + 1;
        let tail = parts.map(|part| {
            let id = self.id(next, part);
            next += part.len() + 1;
            id
        });
        QualifiedName::new(self.id(offset, head), tail)
    }

    fn ty(&self, offset: usize, spelling: &str) -> Type {
        Type::Named(NamedType {
            name: self.qualified_name(offset, spelling),
            arguments: None,
        })
    }

    fn applied(&self, offset: usize, spelling: &str, arguments: Vec<Type>) -> Type {
        Type::Named(NamedType {
            name: self.qualified_name(offset, spelling),
            arguments: Some(arguments.into_iter().map(TypeArgument::Type).collect()),
        })
    }
}

#[test]
fn empty_input_returns_an_empty_module() {
    Source("").assert_items(vec![]);
}

#[test]
fn type_arguments_distinguish_bottom_inference_and_type_expressions() {
    let source = Source("value = mapIf<_Width, !, _>");
    source.assert_items(vec![ModuleItem::Binding {
        name: source.id(0, "value"),
        parameters: None,
        body: BindingBody::Definition(Expr::Name(NameReference {
            name: source.id(8, "mapIf"),
            type_arguments: Some(vec![
                TypeArgument::Type(source.ty(14, "_Width")),
                TypeArgument::Bottom,
                TypeArgument::Infer(source.cursor(25)),
            ]),
        })),
    }]);
}

#[test]
fn bottom_and_inference_are_allowed_only_as_complete_type_arguments() {
    for source in [
        "x: !",
        "x: [!] A",
        "x: [A] !",
        "x: *!",
        "x: Box<A | !>",
        "x: Box<(!)>",
        "x: Box<A | _>",
        "x: Box<(_)>",
    ] {
        assert!(parse_from_str(source).is_err(), "{source}");
    }
}

#[test]
fn attributes_preserve_their_order_and_the_items_they_annotate() {
    let source = Source(
        r#"@export @tag // Between the prefix and the declaration.
        type Panel = [@attr( // Inside the parentheses.
            width ) @default(= defaultWidth(height)) size: Number] {
            @visible value = size
        }
        @source("ui\n.ito") module ui {}"#,
    );
    let id = |spelling| source.id(source.0.find(spelling).unwrap(), spelling);
    let attribute = |name, argument| Attribute {
        name: id(name),
        argument,
    };
    source.assert_module(Module {
        items: vec![
            Attributed {
                attributes: vec![attribute("export", None), attribute("tag", None)],
                item: ModuleItem::TypeDefinition {
                    name: id("Panel"),
                    parameters: None,
                    constructor: vec![Attributed {
                        attributes: vec![
                            attribute("attr", Some(AttributeArg::Identifier(id("width")))),
                            attribute(
                                "default",
                                Some(AttributeArg::Expr(Box::new(Expr::Call {
                                    callee: Box::new(source.name(
                                        source.0.find("defaultWidth").unwrap(),
                                        "defaultWidth",
                                    )),
                                    arguments: vec![
                                        source.name(source.0.find("height").unwrap(), "height"),
                                    ],
                                }))),
                            ),
                        ],
                        item: Parameter {
                            name: id("size"),
                            ty: Some(source.ty(source.0.find("Number").unwrap(), "Number")),
                        },
                    }],
                    bindings: vec![Attributed {
                        attributes: vec![attribute("visible", None)],
                        item: BindingDefinition {
                            name: id("value"),
                            parameters: None,
                            expr: source.name(source.0.rfind("size").unwrap(), "size"),
                        },
                    }],
                },
            },
            Attributed {
                attributes: vec![attribute(
                    "source",
                    Some(AttributeArg::String("ui\n.ito".into())),
                )],
                item: ModuleItem::Module {
                    name: source.id(source.0.rfind("ui").unwrap(), "ui"),
                    body: Module { items: vec![] },
                },
            },
        ],
    });
}

#[test]
fn external_module_declaration_ends_before_the_next_item() {
    let source = Source("@import(\"./ui.ito\") module ui\ntype Panel: {}");
    source.assert_module(Module {
        items: vec![
            Attributed {
                attributes: vec![Attribute {
                    name: source.id(1, "import"),
                    argument: Some(AttributeArg::String("./ui.ito".into())),
                }],
                item: ModuleItem::ExternalModule {
                    name: source.id(source.0.rfind("ui").unwrap(), "ui"),
                },
            },
            plain(ModuleItem::TypeDeclaration {
                name: source.id(source.0.find("Panel").unwrap(), "Panel"),
                parameters: None,
                constructor: None,
                members: vec![],
            }),
        ],
    });
}

#[test]
fn attribute_parentheses_require_a_name_string_or_marked_expression() {
    for (text, unexpected) in [
        ("@tag() f = x", ")"),
        ("@attr(ui.width) f = x", "."),
        ("@attr(width,height) f = x", ","),
        ("@default(f(width)) value = x", "(width)"),
        ("@default(=) value = x", ")"),
    ] {
        assert!(
            matches!(parse_from_str(text), Err(ParseError::Unexpected { cursor, .. })
                if cursor.offset == text.find(unexpected).unwrap()),
            "{text}"
        );
    }
}

#[test]
fn an_attribute_expression_can_contain_attributed_parameters() {
    let source = Source("@outer(= [@inner(= seed) x] x) value = seed");
    source.assert_module(Module {
        items: vec![Attributed {
            attributes: vec![Attribute {
                name: source.id(1, "outer"),
                argument: Some(AttributeArg::Expr(Box::new(Expr::Lambda(Lambda {
                    parameters: vec![Attributed {
                        attributes: vec![Attribute {
                            name: source.id(source.0.find("inner").unwrap(), "inner"),
                            argument: Some(AttributeArg::Expr(Box::new(
                                source.name(source.0.find("seed").unwrap(), "seed"),
                            ))),
                        }],
                        item: Parameter {
                            name: source.id(source.0.find("x]").unwrap(), "x"),
                            ty: None,
                        },
                    }],
                    body: Box::new(source.name(source.0.find("x)").unwrap(), "x")),
                })))),
            }],
            item: ModuleItem::Binding {
                name: source.id(source.0.find("value").unwrap(), "value"),
                parameters: None,
                body: BindingBody::Definition(source.name(source.0.rfind("seed").unwrap(), "seed")),
            },
        }],
    });
}

#[test]
fn attribute_name_and_argument_list_must_be_adjacent() {
    for text in [
        "@ tag f = x",
        "@// comment\ntag f = x",
        "@attr (width) f = x",
        "@attr// comment\n(width) f = x",
    ] {
        assert!(parse_from_str(text).is_err(), "{text}");
    }
}

#[test]
fn bindings_keep_type_parameters_in_declarations_and_definitions() {
    let source =
        Source("map<T, U>: [*T, [T] U] *U\ndraw<T: drawingOf> = [item: T] drawingOf(item)");
    source.assert_items(vec![
        ModuleItem::Binding {
            name: source.id(0, "map"),
            parameters: Some(vec![
                TypeParameter {
                    name: source.id(4, "T"),
                    bounds: vec![],
                },
                TypeParameter {
                    name: source.id(7, "U"),
                    bounds: vec![],
                },
            ]),
            body: BindingBody::Declaration(Type::Function {
                parameters: vec![
                    plain(Type::Array(Box::new(source.ty(13, "T")))),
                    plain(Type::Function {
                        parameters: vec![plain(source.ty(17, "T"))],
                        result: Box::new(source.ty(20, "U")),
                    }),
                ],
                result: Box::new(Type::Array(Box::new(source.ty(24, "U")))),
            }),
        },
        ModuleItem::Binding {
            name: source.id(26, "draw"),
            parameters: Some(vec![TypeParameter {
                name: source.id(31, "T"),
                bounds: vec![ContractRef {
                    name: source.qualified_name(34, "drawingOf"),
                    arguments: None,
                }],
            }]),
            body: BindingBody::Definition(Expr::Lambda(Lambda {
                parameters: vec![plain(Parameter {
                    name: source.id(48, "item"),
                    ty: Some(source.ty(54, "T")),
                })],
                body: Box::new(call(
                    source.name(57, "drawingOf"),
                    vec![source.name(67, "item")],
                )),
            })),
        },
    ]);
}

#[test]
fn implementations_preserve_contract_arguments_and_optional_bodies() {
    let source = Source(
        "impl Image: drawingOf\nimpl Panel: gfx.eq<Point> = panelEquals\nimpl<T: drawingOf> Layer<T>: gfx.drawingOf = [layer] layer.canvas",
    );
    source.assert_items(vec![
        ModuleItem::Impl {
            parameters: None,
            target: source.ty(5, "Image"),
            contract: ContractRef {
                name: source.qualified_name(12, "drawingOf"),
                arguments: None,
            },
            body: None,
        },
        ModuleItem::Impl {
            parameters: None,
            target: source.ty(27, "Panel"),
            contract: ContractRef {
                name: source.qualified_name(34, "gfx.eq"),
                arguments: Some(vec![TypeArgument::Type(source.ty(41, "Point"))]),
            },
            body: Some(source.name(50, "panelEquals")),
        },
        ModuleItem::Impl {
            parameters: Some(vec![TypeParameter {
                name: source.id(67, "T"),
                bounds: vec![ContractRef {
                    name: source.qualified_name(70, "drawingOf"),
                    arguments: None,
                }],
            }]),
            target: source.applied(81, "Layer", vec![source.ty(87, "T")]),
            contract: ContractRef {
                name: source.qualified_name(91, "gfx.drawingOf"),
                arguments: None,
            },
            body: Some(Expr::Lambda(Lambda {
                parameters: vec![plain(Parameter {
                    name: source.id(108, "layer"),
                    ty: None,
                })],
                body: Box::new(Expr::Member {
                    base: Box::new(source.name(115, "layer")),
                    name: reference(source.id(121, "canvas")),
                }),
            })),
        },
    ]);
}

#[test]
fn implementation_equal_sign_requires_a_body() {
    let source = Source("impl Panel: drawingOf =");
    let error = parse_from_str(source.0).unwrap_err();
    assert!(matches!(
        error,
        ParseError::Unexpected { expected, cursor }
            if expected == "an identifier, a string literal, (, [, *, <, or ?"
                && cursor == source.cursor(source.0.len())
    ));
}

#[test]
fn contracts_keep_type_parameters_and_result_types() {
    let source =
        Source("contract drawingOf: gfx.Canvas\nmodule compare { contract eq<Rhs>: [Rhs](Bool) }");
    source.assert_items(vec![
        ModuleItem::Contract {
            name: source.id(9, "drawingOf"),
            parameters: None,
            result: source.ty(20, "gfx.Canvas"),
        },
        ModuleItem::Module {
            name: source.id(38, "compare"),
            body: Module {
                items: vec![plain(ModuleItem::Contract {
                    name: source.id(57, "eq"),
                    parameters: Some(vec![TypeParameter {
                        name: source.id(60, "Rhs"),
                        bounds: vec![],
                    }]),
                    result: Type::Function {
                        parameters: vec![plain(source.ty(67, "Rhs"))],
                        result: Box::new(Type::Group(Box::new(source.ty(72, "Bool")))),
                    },
                })],
            },
        },
    ]);
}

#[test]
fn aliases_preserve_type_parameters_and_applied_type_arguments() {
    let source = Source("alias PairOf<T> = tuples.Pair<T, T>\nalias eqPoint = compare.eq<Point>");
    source.assert_items(vec![
        ModuleItem::Alias {
            name: source.id(6, "PairOf"),
            parameters: Some(vec![TypeParameter {
                name: source.id(13, "T"),
                bounds: vec![],
            }]),
            target: source.qualified_name(18, "tuples.Pair"),
            type_arguments: Some(vec![
                TypeArgument::Type(source.ty(30, "T")),
                TypeArgument::Type(source.ty(33, "T")),
            ]),
        },
        ModuleItem::Alias {
            name: source.id(42, "eqPoint"),
            parameters: None,
            target: source.qualified_name(52, "compare.eq"),
            type_arguments: Some(vec![TypeArgument::Type(source.ty(63, "Point"))]),
        },
    ]);
}

#[test]
fn aliases_preserve_local_names_and_qualified_targets() {
    let source =
        Source("module ui { alias Card = panels.Panel }\nalias Controls = ui\ncard = <ui.Card/>");
    source.assert_items(vec![
        ModuleItem::Module {
            name: source.id(7, "ui"),
            body: Module {
                items: vec![plain(ModuleItem::Alias {
                    name: source.id(18, "Card"),
                    parameters: None,
                    target: source.qualified_name(25, "panels.Panel"),
                    type_arguments: None,
                })],
            },
        },
        ModuleItem::Alias {
            name: source.id(46, "Controls"),
            parameters: None,
            target: source.qualified_name(57, "ui"),
            type_arguments: None,
        },
        ModuleItem::Binding {
            name: source.id(60, "card"),
            parameters: None,
            body: BindingBody::Definition(Expr::Tag(Tag {
                name: source.qualified_name(68, "ui.Card"),
                arguments: vec![],
                children: None,
            })),
        },
    ]);
}

#[test]
fn aliases_require_an_equal_sign_before_the_target() {
    let source = Source("alias Card panels.Panel");
    let error = parse_from_str(source.0).unwrap_err();
    assert!(matches!(
        error,
        ParseError::Unexpected { expected, cursor }
            if expected == "=" && cursor == source.cursor(11)
    ));
}

#[test]
fn inline_modules_preserve_nesting_and_leave_following_items_at_root() {
    let source = Source(
        "module ui { module controls { type Panel: {} } }\nmodule empty {}\npanel = <ui.controls.Panel/>",
    );
    source.assert_items(vec![
        ModuleItem::Module {
            name: source.id(7, "ui"),
            body: Module {
                items: vec![plain(ModuleItem::Module {
                    name: source.id(19, "controls"),
                    body: Module {
                        items: vec![plain(ModuleItem::TypeDeclaration {
                            name: source.id(35, "Panel"),
                            parameters: None,
                            constructor: None,
                            members: vec![],
                        })],
                    },
                })],
            },
        },
        ModuleItem::Module {
            name: source.id(56, "empty"),
            body: Module { items: vec![] },
        },
        ModuleItem::Binding {
            name: source.id(65, "panel"),
            parameters: None,
            body: BindingBody::Definition(Expr::Tag(Tag {
                name: source.qualified_name(74, "ui.controls.Panel"),
                arguments: vec![],
                children: None,
            })),
        },
    ]);
}

#[test]
fn type_members_can_declare_their_own_type_parameters() {
    let source = Source(
        "type Box<T>: { map<U>: [[T] U] U }\ntype Ribbon<T> = [value: T] { map<U> = [f: [T] U] f(value) }",
    );
    source.assert_items(vec![
        ModuleItem::TypeDeclaration {
            name: source.id(5, "Box"),
            parameters: Some(vec![TypeParameter {
                name: source.id(9, "T"),
                bounds: vec![],
            }]),
            constructor: None,
            members: vec![plain(TypeMember {
                name: source.id(15, "map"),
                parameters: Some(vec![TypeParameter {
                    name: source.id(19, "U"),
                    bounds: vec![],
                }]),
                ty: Type::Function {
                    parameters: vec![plain(Type::Function {
                        parameters: vec![plain(source.ty(25, "T"))],
                        result: Box::new(source.ty(28, "U")),
                    })],
                    result: Box::new(source.ty(31, "U")),
                },
            })],
        },
        ModuleItem::TypeDefinition {
            name: source.id(40, "Ribbon"),
            parameters: Some(vec![TypeParameter {
                name: source.id(47, "T"),
                bounds: vec![],
            }]),
            constructor: vec![plain(Parameter {
                name: source.id(53, "value"),
                ty: Some(source.ty(60, "T")),
            })],
            bindings: vec![plain(BindingDefinition {
                name: source.id(65, "map"),
                parameters: Some(vec![TypeParameter {
                    name: source.id(69, "U"),
                    bounds: vec![],
                }]),
                expr: Expr::Lambda(Lambda {
                    parameters: vec![plain(Parameter {
                        name: source.id(75, "f"),
                        ty: Some(Type::Function {
                            parameters: vec![plain(source.ty(79, "T"))],
                            result: Box::new(source.ty(82, "U")),
                        }),
                    })],
                    body: Box::new(call(source.name(85, "f"), vec![source.name(87, "value")])),
                }),
            })],
        },
    ]);
}

#[test]
fn type_definitions_keep_constructor_parameters_and_local_bindings() {
    let source = Source(
        "type Panel<T> = [width: Width,] {\n    base = compute(width)\n    drawing = render(base)\n}\ntype Br = [] {}",
    );
    source.assert_items(vec![
        ModuleItem::TypeDefinition {
            name: source.id(5, "Panel"),
            parameters: Some(vec![TypeParameter {
                name: source.id(11, "T"),
                bounds: vec![],
            }]),
            constructor: vec![plain(Parameter {
                name: source.id(17, "width"),
                ty: Some(source.ty(24, "Width")),
            })],
            bindings: vec![
                plain(BindingDefinition {
                    name: source.id(38, "base"),
                    parameters: None,
                    expr: Expr::Call {
                        callee: Box::new(source.name(45, "compute")),
                        arguments: vec![source.name(53, "width")],
                    },
                }),
                plain(BindingDefinition {
                    name: source.id(64, "drawing"),
                    parameters: None,
                    expr: Expr::Call {
                        callee: Box::new(source.name(74, "render")),
                        arguments: vec![source.name(81, "base")],
                    },
                }),
            ],
        },
        ModuleItem::TypeDefinition {
            name: source.id(94, "Br"),
            parameters: None,
            constructor: vec![],
            bindings: vec![],
        },
    ]);
}

#[test]
fn function_types_can_appear_in_constructors_and_members() {
    let source = Source(
        "type Pipeline: [[Input, Context,] Output | Failure] { next: [] [Output] Result, either: ([A] B) | C }",
    );
    source.assert_items(vec![ModuleItem::TypeDeclaration {
        name: source.id(5, "Pipeline"),
        parameters: None,
        constructor: Some(vec![plain(Type::Function {
            parameters: vec![
                plain(source.ty(17, "Input")),
                plain(source.ty(24, "Context")),
            ],
            result: Box::new(Type::Union(vec![
                source.ty(34, "Output"),
                source.ty(43, "Failure"),
            ])),
        })]),
        members: vec![
            plain(TypeMember {
                name: source.id(54, "next"),
                parameters: None,
                ty: Type::Function {
                    parameters: vec![],
                    result: Box::new(Type::Function {
                        parameters: vec![plain(source.ty(64, "Output"))],
                        result: Box::new(source.ty(72, "Result")),
                    }),
                },
            }),
            plain(TypeMember {
                name: source.id(80, "either"),
                parameters: None,
                ty: Type::Union(vec![
                    Type::Group(Box::new(Type::Function {
                        parameters: vec![plain(source.ty(90, "A"))],
                        result: Box::new(source.ty(93, "B")),
                    })),
                    source.ty(98, "C"),
                ]),
            }),
        ],
    }]);
}

#[test]
fn binding_declarations_and_definitions_keep_module_order() {
    let source = Source("type A: {}\nmake: [A] A\nempty: [] A\nvalue = make");
    source.assert_items(vec![
        ModuleItem::TypeDeclaration {
            name: source.id(5, "A"),
            parameters: None,
            constructor: None,
            members: vec![],
        },
        ModuleItem::Binding {
            name: source.id(11, "make"),
            parameters: None,
            body: BindingBody::Declaration(Type::Function {
                parameters: vec![plain(source.ty(18, "A"))],
                result: Box::new(source.ty(21, "A")),
            }),
        },
        ModuleItem::Binding {
            name: source.id(23, "empty"),
            parameters: None,
            body: BindingBody::Declaration(Type::Function {
                parameters: vec![],
                result: Box::new(source.ty(33, "A")),
            }),
        },
        ModuleItem::Binding {
            name: source.id(35, "value"),
            parameters: None,
            body: BindingBody::Definition(source.name(43, "make")),
        },
    ]);
}

#[test]
fn type_declarations_keep_their_names_and_source_order() {
    let s = Source("// file\ntype// name\r\nCanvas// signature\n:{} type _Width2:{}");
    s.assert_items(vec![
        ModuleItem::TypeDeclaration {
            name: s.id(21, "Canvas"),
            parameters: None,
            constructor: None,
            members: vec![],
        },
        ModuleItem::TypeDeclaration {
            name: s.id(49, "_Width2"),
            parameters: None,
            constructor: None,
            members: vec![],
        },
    ]);
}

#[test]
fn constructor_and_member_lists_keep_their_order_and_source() {
    let s = Source(concat!(
        "type Panel: [ui.Width, Height,] // members\n",
        "{ width: ui.layout.Width, height: Height, } type Br: [] {} // next\n",
        "type Size: {}",
    ));
    s.assert_items(vec![
        ModuleItem::TypeDeclaration {
            name: s.id(5, "Panel"),
            parameters: None,
            constructor: Some(vec![plain(s.ty(13, "ui.Width")), plain(s.ty(23, "Height"))]),
            members: vec![
                plain(TypeMember {
                    name: s.id(45, "width"),
                    parameters: None,
                    ty: s.ty(52, "ui.layout.Width"),
                }),
                plain(TypeMember {
                    name: s.id(69, "height"),
                    parameters: None,
                    ty: s.ty(77, "Height"),
                }),
            ],
        },
        ModuleItem::TypeDeclaration {
            name: s.id(92, "Br"),
            parameters: None,
            constructor: Some(vec![]),
            members: vec![],
        },
        ModuleItem::TypeDeclaration {
            name: s.id(115, "Size"),
            parameters: None,
            constructor: None,
            members: vec![],
        },
    ]);
}

#[test]
fn explicit_empty_type_parameters_and_arguments_are_preserved() {
    let s = Source("type A<>: [A<>, A] {}");
    s.assert_items(vec![ModuleItem::TypeDeclaration {
        name: s.id(5, "A"),
        parameters: Some(vec![]),
        constructor: Some(vec![
            plain(s.applied(11, "A", vec![])),
            plain(s.ty(16, "A")),
        ]),
        members: vec![],
    }]);
}

#[test]
fn type_parameters_keep_bounds_and_type_arguments_in_order() {
    let s =
        Source("type Pair<T: ui.draw & eq<U>, U,>: [T, U] { values: ui.List<Pair<*T | U, U>> }");
    let array = Type::Array(Box::new(s.ty(66, "T")));
    let union = Type::Union(vec![array, s.ty(70, "U")]);
    let pair = s.applied(60, "Pair", vec![union, s.ty(73, "U")]);

    s.assert_items(vec![ModuleItem::TypeDeclaration {
        name: s.id(5, "Pair"),
        parameters: Some(vec![
            TypeParameter {
                name: s.id(10, "T"),
                bounds: vec![
                    ContractRef {
                        name: s.qualified_name(13, "ui.draw"),
                        arguments: None,
                    },
                    ContractRef {
                        name: s.qualified_name(23, "eq"),
                        arguments: Some(vec![TypeArgument::Type(s.ty(26, "U"))]),
                    },
                ],
            },
            TypeParameter {
                name: s.id(30, "U"),
                bounds: vec![],
            },
        ]),
        constructor: Some(vec![plain(s.ty(36, "T")), plain(s.ty(39, "U"))]),
        members: vec![plain(TypeMember {
            name: s.id(44, "values"),
            parameters: None,
            ty: s.applied(52, "ui.List", vec![pair]),
        })],
    }]);
}

#[test]
fn union_types_keep_their_alternatives_in_constructor_and_member_positions() {
    let s = Source("type Panel: [A|ui.B|A, C] { width: D | E }");
    s.assert_items(vec![ModuleItem::TypeDeclaration {
        name: s.id(5, "Panel"),
        parameters: None,
        constructor: Some(vec![
            plain(Type::Union(vec![
                s.ty(13, "A"),
                s.ty(15, "ui.B"),
                s.ty(20, "A"),
            ])),
            plain(s.ty(23, "C")),
        ]),
        members: vec![plain(TypeMember {
            name: s.id(28, "width"),
            parameters: None,
            ty: Type::Union(vec![s.ty(35, "D"), s.ty(39, "E")]),
        })],
    }]);
}

#[test]
fn array_prefix_binds_more_tightly_than_union_unless_grouped() {
    let s = Source("type Layer: [*A | B] { children: **(A | ui.B) }");
    let array = Type::Array(Box::new(s.ty(14, "A")));
    let union = Type::Union(vec![s.ty(36, "A"), s.ty(40, "ui.B")]);
    let group = Type::Group(Box::new(union));
    let inner = Type::Array(Box::new(group));

    s.assert_items(vec![ModuleItem::TypeDeclaration {
        name: s.id(5, "Layer"),
        parameters: None,
        constructor: Some(vec![plain(Type::Union(vec![array, s.ty(18, "B")]))]),
        members: vec![plain(TypeMember {
            name: s.id(23, "children"),
            parameters: None,
            ty: Type::Array(Box::new(inner)),
        })],
    }]);
}

fn member(base: Expr, name: Identifier) -> Expr {
    Expr::Member {
        base: Box::new(base),
        name: reference(name),
    }
}

fn reference(name: Identifier) -> NameReference {
    NameReference {
        name,
        type_arguments: None,
    }
}

fn call(callee: Expr, arguments: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(callee),
        arguments,
    }
}

#[test]
fn a_binding_chains_calls_and_members_in_source_order() {
    let s = Source(
        "type Canvas: {} drawing = panel.paint(make(width), height,).canvas() copy = drawing",
    );
    let paint = member(s.name(26, "panel"), s.id(32, "paint"));
    let width = call(s.name(38, "make"), vec![s.name(43, "width")]);
    let painted = call(paint, vec![width, s.name(51, "height")]);
    let canvas = member(painted, s.id(60, "canvas"));

    s.assert_items(vec![
        ModuleItem::TypeDeclaration {
            name: s.id(5, "Canvas"),
            parameters: None,
            constructor: None,
            members: vec![],
        },
        ModuleItem::Binding {
            name: s.id(16, "drawing"),
            parameters: None,
            body: BindingBody::Definition(call(canvas, vec![])),
        },
        ModuleItem::Binding {
            name: s.id(69, "copy"),
            parameters: None,
            body: BindingBody::Definition(s.name(76, "drawing")),
        },
    ]);
}

#[test]
fn type_applications_compose_with_members_and_calls() {
    let source = Source(
        "x = pkg.make<Panel>()(p).view\ny = measure<A | B, Point>(p)\nz = ops.make<Panel>(p).sizeOf<Width>",
    );
    source.assert_items(vec![
        ModuleItem::Binding {
            name: source.id(0, "x"),
            parameters: None,
            body: BindingBody::Definition(member(
                call(
                    call(
                        Expr::Member {
                            base: Box::new(source.name(4, "pkg")),
                            name: NameReference {
                                name: source.id(8, "make"),
                                type_arguments: Some(vec![TypeArgument::Type(
                                    source.ty(13, "Panel"),
                                )]),
                            },
                        },
                        vec![],
                    ),
                    vec![source.name(22, "p")],
                ),
                source.id(25, "view"),
            )),
        },
        ModuleItem::Binding {
            name: source.id(30, "y"),
            parameters: None,
            body: BindingBody::Definition(call(
                Expr::Name(NameReference {
                    name: source.id(34, "measure"),
                    type_arguments: Some(vec![
                        TypeArgument::Type(Type::Union(vec![
                            source.ty(42, "A"),
                            source.ty(46, "B"),
                        ])),
                        TypeArgument::Type(source.ty(49, "Point")),
                    ]),
                }),
                vec![source.name(56, "p")],
            )),
        },
        ModuleItem::Binding {
            name: source.id(59, "z"),
            parameters: None,
            body: BindingBody::Definition(Expr::Member {
                base: Box::new(call(
                    Expr::Member {
                        base: Box::new(source.name(63, "ops")),
                        name: NameReference {
                            name: source.id(67, "make"),
                            type_arguments: Some(vec![TypeArgument::Type(source.ty(72, "Panel"))]),
                        },
                    },
                    vec![source.name(79, "p")],
                )),
                name: NameReference {
                    name: source.id(82, "sizeOf"),
                    type_arguments: Some(vec![TypeArgument::Type(source.ty(89, "Width"))]),
                },
            }),
        },
    ]);
}

#[test]
fn type_arguments_can_only_follow_a_name_or_member_once() {
    for text in [
        "x = make<Panel><Color>",
        "x = pkg.make<Panel><Color>",
        "x = make(p)<Color>",
        "x = (make)<Color>",
    ] {
        assert!(
            matches!(parse_from_str(text), Err(ParseError::Unexpected { cursor, .. })
                if cursor.offset == text.rfind('<').unwrap()),
            "{text}"
        );
    }
}

#[test]
fn unfinished_expressions_report_the_missing_part() {
    let expression_start = "an identifier, a string literal, (, [, *, <, or ?";
    for (text, expected, offset) in [
        ("x =", expression_start, 3),
        ("x = f.", "an identifier", 6),
        ("x = f<A", ">", 7),
        ("x = f(a", ")", 7),
        ("x = f(,)", expression_start, 6),
        ("x = f(a,,b)", expression_start, 8),
        ("x = f():", "*, (, [, or an identifier", 8),
    ] {
        let error = parse_from_str(text).unwrap_err();
        assert!(
            matches!(&error, ParseError::Unexpected { expected: actual, cursor }
            if actual == expected && cursor.offset == offset),
            "{text:?}: {error}"
        );
    }
}

#[test]
fn lambdas_read_full_result_expressions_and_can_be_grouped_before_a_call() {
    let source = Source("f = ([x] [y] f(y): R)(a)");
    source.assert_items(vec![ModuleItem::Binding {
        name: source.id(0, "f"),
        parameters: None,
        body: BindingBody::Definition(call(
            Expr::Body(Body {
                result: Box::new(Expr::Lambda(Lambda {
                    parameters: vec![plain(Parameter {
                        name: source.id(6, "x"),
                        ty: None,
                    })],
                    body: Box::new(Expr::Lambda(Lambda {
                        parameters: vec![plain(Parameter {
                            name: source.id(10, "y"),
                            ty: None,
                        })],
                        body: Box::new(Expr::Ascribed {
                            expr: Box::new(call(source.name(13, "f"), vec![source.name(15, "y")])),
                            ty: source.ty(19, "R"),
                        }),
                    })),
                })),
                bindings: None,
            }),
            vec![source.name(22, "a")],
        )),
    }]);
}

#[test]
fn a_block_ends_its_expression_before_an_ungrouped_call_or_member() {
    for text in [
        "r = (f) {}(x)",
        "r = (f) {}.width",
        "r = [x] (f(x)) {}(a)",
        "r = [x] (f(x)) {}.width",
    ] {
        let error = parse_from_str(text).unwrap_err();
        assert_eq!(error.cursor().offset, text.find('}').unwrap() + 1);
    }
}

#[test]
fn a_grouped_lambda_can_be_called_after_its_body_block() {
    let source = Source("r = ([x] (f(x)) { f = make })(a).width");
    source.assert_items(vec![ModuleItem::Binding {
        name: source.id(0, "r"),
        parameters: None,
        body: BindingBody::Definition(Expr::Member {
            base: Box::new(call(
                Expr::Body(Body {
                    result: Box::new(Expr::Lambda(Lambda {
                        parameters: vec![plain(Parameter {
                            name: source.id(6, "x"),
                            ty: None,
                        })],
                        body: Box::new(Expr::Body(Body {
                            result: Box::new(call(
                                source.name(10, "f"),
                                vec![source.name(12, "x")],
                            )),
                            bindings: Some(vec![plain(BindingDefinition {
                                name: source.id(18, "f"),
                                parameters: None,
                                expr: source.name(22, "make"),
                            })]),
                        })),
                    })),
                    bindings: None,
                }),
                vec![source.name(30, "a")],
            )),
            name: reference(source.id(33, "width")),
        }),
    }]);
}

#[test]
fn a_tag_child_with_a_block_can_be_followed_by_another_child() {
    let source = Source("r = <Row>(a) {} (b)</Row>");
    source.assert_items(vec![ModuleItem::Binding {
        name: source.id(0, "r"),
        parameters: None,
        body: BindingBody::Definition(Expr::Tag(Tag {
            name: source.qualified_name(5, "Row"),
            arguments: vec![],
            children: Some(vec![
                Expr::Body(Body {
                    result: Box::new(source.name(10, "a")),
                    bindings: Some(vec![]),
                }),
                Expr::Body(Body {
                    result: Box::new(source.name(17, "b")),
                    bindings: None,
                }),
            ]),
        })),
    }]);
}

#[test]
fn body_bindings_can_declare_their_own_type_parameters() {
    let source = Source("result = (helper<Width>(w)) { helper<T> = [x: T] x }");
    source.assert_items(vec![ModuleItem::Binding {
        name: source.id(0, "result"),
        parameters: None,
        body: BindingBody::Definition(Expr::Body(Body {
            result: Box::new(call(
                Expr::Name(NameReference {
                    name: source.id(10, "helper"),
                    type_arguments: Some(vec![TypeArgument::Type(source.ty(17, "Width"))]),
                }),
                vec![source.name(24, "w")],
            )),
            bindings: Some(vec![plain(BindingDefinition {
                name: source.id(30, "helper"),
                parameters: Some(vec![TypeParameter {
                    name: source.id(37, "T"),
                    bounds: vec![],
                }]),
                expr: Expr::Lambda(Lambda {
                    parameters: vec![plain(Parameter {
                        name: source.id(43, "x"),
                        ty: Some(source.ty(46, "T")),
                    })],
                    body: Box::new(source.name(49, "x")),
                }),
            })]),
        })),
    }]);
}

#[test]
fn branching_keeps_lambdas_local_bindings_and_annotated_literals() {
    let source = Source(r#"x = ?(a,b)[[p: Panel, q] (out) { out = *(p, q, "幅\n":Text,) },]"#);
    source.assert_items(vec![ModuleItem::Binding {
        name: source.id(0, "x"),
        parameters: None,
        body: BindingBody::Definition(Expr::Match {
            arguments: vec![source.name(6, "a"), source.name(8, "b")],
            branches: vec![Lambda {
                parameters: vec![
                    plain(Parameter {
                        name: source.id(12, "p"),
                        ty: Some(source.ty(15, "Panel")),
                    }),
                    plain(Parameter {
                        name: source.id(22, "q"),
                        ty: None,
                    }),
                ],
                body: Box::new(Expr::Body(Body {
                    result: Box::new(source.name(26, "out")),
                    bindings: Some(vec![plain(BindingDefinition {
                        name: source.id(33, "out"),
                        parameters: None,
                        expr: Expr::Array(vec![
                            source.name(41, "p"),
                            source.name(44, "q"),
                            Expr::Ascribed {
                                expr: Box::new(Expr::Literal("幅\n".into())),
                                ty: source.ty(source.0.find("Text").unwrap(), "Text"),
                            },
                        ]),
                    })]),
                })),
            }],
        }),
    }]);
}

#[test]
fn tag_children_keep_adjacent_bodies_separate() {
    let source = Source(r#"x = <ui.Row width=("1":Width)>(a)(b)<Leaf/>"text"</ui.Row>"#);
    source.assert_items(vec![ModuleItem::Binding {
        name: source.id(0, "x"),
        parameters: None,
        body: BindingBody::Definition(Expr::Tag(Tag {
            name: source.qualified_name(5, "ui.Row"),
            arguments: vec![TagArgument {
                name: source.id(12, "width"),
                value: Expr::Body(Body {
                    result: Box::new(Expr::Ascribed {
                        expr: Box::new(Expr::Literal("1".into())),
                        ty: source.ty(23, "Width"),
                    }),
                    bindings: None,
                }),
            }],
            children: Some(vec![
                Expr::Body(Body {
                    result: Box::new(source.name(31, "a")),
                    bindings: None,
                }),
                Expr::Body(Body {
                    result: Box::new(source.name(34, "b")),
                    bindings: None,
                }),
                Expr::Tag(Tag {
                    name: source.qualified_name(37, "Leaf"),
                    arguments: vec![],
                    children: None,
                }),
                Expr::Literal("text".into()),
            ]),
        })),
    }]);
}

#[test]
fn a_type_annotation_applies_to_the_call_before_member_access() {
    let source = Source("x = (f(): A | B).member");
    source.assert_items(vec![ModuleItem::Binding {
        name: source.id(0, "x"),
        parameters: None,
        body: BindingBody::Definition(Expr::Member {
            base: Box::new(Expr::Body(Body {
                result: Box::new(Expr::Ascribed {
                    expr: Box::new(Expr::Call {
                        callee: Box::new(source.name(5, "f")),
                        arguments: vec![],
                    }),
                    ty: Type::Union(vec![source.ty(10, "A"), source.ty(14, "B")]),
                }),
                bindings: None,
            })),
            name: reference(source.id(17, "member")),
        }),
    }]);
}

#[test]
fn malformed_tags_and_invalid_escapes_report_their_positions() {
    for (text, expected, offset) in [
        ("x = <Row></Leaf>", "closing tag </Row>", 11),
        ("x = < Row/>", "an adjacent token", 5),
        ("x = <Row/ >", "an adjacent token", 9),
        ("x = <Row>< /Row>", "an adjacent token", 10),
        (r#"x = <P width="1":Width/>"#, "/ or >", 16),
        (r#"x = "幅\q""#, "a valid string escape", 8),
    ] {
        assert!(matches!(
            parse_from_str(text),
            Err(ParseError::Unexpected { expected: actual, cursor })
                if actual == expected && cursor == Source(text).cursor(offset)
        ));
    }
}

#[test]
fn malformed_signatures_report_the_missing_part() {
    let type_start = "*, (, [, or an identifier";
    for (text, expected, offset) in [
        ("type Br", ": or =", 7),
        ("type Br = {}", "[", 10),
        ("type Br = [] { x: A }", "=", 16),
        ("type Br<,>", "an identifier", 8),
        ("type Br<T U>", ">", 10),
        ("type Br<T:", "an identifier", 10),
        ("type Br<T: C &>", "an identifier", 14),
        ("type Br: [X<,>]", "a type argument", 12),
        ("type Br: [X<A,,>]", "a type argument", 14),
        ("type Br: [X<A]", ">", 13),
        ("type Br:", "{", 8),
        ("type Br: []", "{", 11),
        ("type Br: [] type Other: {}", "{", 12),
        ("type Br: [,]", type_start, 10),
        ("type Br: [A B]", "]", 12),
        ("type Br: [A", "]", 11),
        ("type Br: [|A]", type_start, 10),
        ("type Br: [A|, B]", type_start, 12),
        ("type Br: [A||B]", type_start, 12),
        ("type Br: [*]", type_start, 11),
        ("type Br: [()]", type_start, 11),
        ("type Br: [(A|)]", type_start, 13),
        ("type Br: [*(A]", ")", 13),
        ("type Br: [ui.]", "an identifier", 13),
        ("type Br: [ui..A]", "an identifier", 13),
        ("type Br: { x }", ":", 13),
        ("type Br: { x: }", type_start, 14),
        ("type Br: { x: A | }", type_start, 18),
        ("type Br: { x: ui. }", "an identifier", 18),
        ("type Br: { x: A", "}", 15),
    ] {
        let error = parse_from_str(text).unwrap_err();
        assert!(
            matches!(error, ParseError::Unexpected { expected: ref actual, cursor, .. }
            if actual == expected && cursor.offset == offset),
            "{text:?}: {error}"
        );
    }
}

#[test]
fn malformed_type_declarations_report_the_expected_token_at_its_position() {
    for (text, expected, offset) in [
        ("typeName", ": or =", 8),
        ("type )", "an identifier", 5),
        ("type ", "an identifier", 5),
        ("type A:{} type", "an identifier", 14),
    ] {
        let error = parse_from_str(text).unwrap_err();
        assert!(
            matches!(error, ParseError::Unexpected { expected: ref actual, cursor, .. }
            if actual == expected && cursor.offset == offset),
            "{text:?}: {error}"
        );
    }
}

#[test]
fn invalid_identifiers_report_the_violated_rule_at_the_word_start() {
    let start = "an identifier starting with an ASCII letter or '_'";
    let spelling = "an identifier containing only ASCII letters, digits, or '_'";
    for (text, expected, offset) in [
        ("type 2D", start, 5),
        ("type _: {}", "an identifier other than '_'", 5),
        ("type A: {} type 9幅", start, 16),
        ("type A;", spelling, 5),
        ("type A-B", spelling, 5),
        ("type A: [ui.B幅] {}", spelling, 12),
    ] {
        let error = parse_from_str(text).unwrap_err();
        assert!(
            matches!(&error, ParseError::Unexpected { expected: actual, cursor }
                if actual == expected && cursor.offset == offset),
            "{text:?}: {error}"
        );
    }
}

#[test]
fn comments_and_whitespace_form_an_empty_module() {
    Source("// 幅\r\n ").assert_items(vec![]);
}

#[test]
fn both_parse_apis_report_the_closing_paren_after_trivia() {
    let text = "// 幅\r\n )";
    let closing_paren = text.find(')').unwrap();

    let text_error = parse_from_str(text).unwrap_err();
    assert!(
        matches!(text_error, ParseError::Unexpected { expected, cursor } if expected == "end of input" && cursor.offset == closing_paren)
    );

    let reader_error = parse(text.as_bytes()).unwrap_err();
    assert!(
        matches!(reader_error, ParseError::Unexpected { expected, cursor } if expected == "end of input" && cursor.offset == closing_paren)
    );
}

#[test]
fn invalid_utf8_reports_the_reader_position() {
    let error = parse(&b"\n\xff"[..]).unwrap_err();
    let ParseError::Lexical(LexError::Input { cursor, cause }) = error else {
        panic!("expected an input error");
    };
    assert_eq!(cause.kind(), ErrorKind::InvalidData);
    assert_eq!(cursor.offset, 1);
}
#[test]
fn invalid_utf8_after_trivia_is_reported_at_the_failed_read() {
    let input = &b"// note\r\nword\xff"[..];
    let error = parse(input).unwrap_err();
    assert!(matches!(error, ParseError::Lexical(_)));
    assert_eq!(error.cursor().offset, input.len() - 1);
}
