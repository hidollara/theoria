use super::attribute::{attribute, attributed};
use super::expr::{binding_definition, expr, parameter};
use super::identifier::{identifier, qualified_name};
use super::rule::{Rule, choice, keyword, list, optional, recursive, repeated, sequence, symbol};
use super::types::{contract_ref, ty, type_arguments, type_parameters};
use super::util::delimited;
use crate::ito::lexer::Symbol;
use crate::syntax::{
    Attribute, Attributed, BindingBody, BindingDefinition, Expr, Module, ModuleItem, Parameter,
    Type, TypeMember,
};

enum TypeBody {
    Declaration {
        constructor: Option<Vec<Attributed<Type>>>,
        members: Vec<Attributed<TypeMember>>,
    },
    Definition {
        constructor: Vec<Attributed<Parameter>>,
        bindings: Vec<Attributed<BindingDefinition>>,
    },
}

pub(super) fn body() -> Rule<Module> {
    let expr = expr();
    let attribute = attribute(expr.clone());
    let ty = ty(attribute.clone());
    recursive(|body| {
        repeated(attributed(
            attribute.clone(),
            choice([
                module_item(body),
                alias(ty.clone()),
                type_item(attribute, expr.clone(), ty.clone()),
                contract(ty.clone()),
                implementation(expr.clone(), ty.clone()),
                binding(expr, ty),
            ]),
        ))
        .map(|items| Module { items })
    })
}

fn module_item(body: Rule<Module>) -> Rule<ModuleItem> {
    sequence![
        keyword("module"),
        identifier(),
        optional(delimited(
            symbol(Symbol::OpenBrace),
            body,
            symbol(Symbol::CloseBrace),
        )),
    ]
    .map(|(_, name, body)| match body {
        Some(body) => ModuleItem::Module { name, body },
        None => ModuleItem::ExternalModule { name },
    })
}

fn alias(ty: Rule<Type>) -> Rule<ModuleItem> {
    sequence![
        keyword("alias"),
        identifier(),
        optional(type_parameters(ty.clone())),
        symbol(Symbol::Equal),
        qualified_name(),
        optional(type_arguments(ty)),
    ]
    .map(
        |(_, name, parameters, _, target, type_arguments)| ModuleItem::Alias {
            name,
            parameters,
            target,
            type_arguments,
        },
    )
}

fn type_item(attribute: Rule<Attribute>, expr: Rule<Expr>, ty: Rule<Type>) -> Rule<ModuleItem> {
    sequence![
        keyword("type"),
        identifier(),
        optional(type_parameters(ty.clone())),
        choice([
            type_declaration(attribute.clone(), ty.clone()),
            type_definition(attribute, expr, ty),
        ]),
    ]
    .map(|(_, name, parameters, body)| match body {
        TypeBody::Declaration {
            constructor,
            members,
        } => ModuleItem::TypeDeclaration {
            name,
            parameters,
            constructor,
            members,
        },
        TypeBody::Definition {
            constructor,
            bindings,
        } => ModuleItem::TypeDefinition {
            name,
            parameters,
            constructor,
            bindings,
        },
    })
}

fn contract(ty: Rule<Type>) -> Rule<ModuleItem> {
    sequence![
        keyword("contract"),
        identifier(),
        optional(type_parameters(ty.clone())),
        symbol(Symbol::Colon),
        ty,
    ]
    .map(|(_, name, parameters, _, result)| ModuleItem::Contract {
        name,
        parameters,
        result,
    })
}

fn implementation(expr: Rule<Expr>, ty: Rule<Type>) -> Rule<ModuleItem> {
    sequence![
        keyword("impl"),
        optional(type_parameters(ty.clone())),
        ty.clone(),
        symbol(Symbol::Colon),
        contract_ref(ty),
        optional(sequence![symbol(Symbol::Equal), expr]),
    ]
    .map(
        |(_, parameters, target, _, contract, body)| ModuleItem::Impl {
            parameters,
            target,
            contract,
            body: body.map(|(_, expr)| expr),
        },
    )
}

fn type_declaration(attribute: Rule<Attribute>, ty: Rule<Type>) -> Rule<TypeBody> {
    use Symbol::{CloseBrace, CloseBracket, Colon, Comma, OpenBrace, OpenBracket};

    let constructor = list(
        symbol(OpenBracket),
        attributed(attribute.clone(), ty.clone()),
        symbol(Comma),
        symbol(CloseBracket),
    );
    let members = list(
        symbol(OpenBrace),
        attributed(attribute, type_member(ty)),
        symbol(Comma),
        symbol(CloseBrace),
    );
    sequence![symbol(Colon), optional(constructor), members].map(|(_, constructor, members)| {
        TypeBody::Declaration {
            constructor,
            members,
        }
    })
}

fn type_member(ty: Rule<Type>) -> Rule<TypeMember> {
    sequence![
        identifier(),
        optional(type_parameters(ty.clone())),
        symbol(Symbol::Colon),
        ty,
    ]
    .map(|(name, parameters, _, ty)| TypeMember {
        name,
        parameters,
        ty,
    })
}

fn type_definition(attribute: Rule<Attribute>, expr: Rule<Expr>, ty: Rule<Type>) -> Rule<TypeBody> {
    use Symbol::{CloseBrace, CloseBracket, Comma, Equal, OpenBrace, OpenBracket};

    let constructor = list(
        symbol(OpenBracket),
        attributed(attribute.clone(), parameter(ty.clone())),
        symbol(Comma),
        symbol(CloseBracket),
    );
    let bindings = delimited(
        symbol(OpenBrace),
        repeated(attributed(attribute, binding_definition(expr, ty))),
        symbol(CloseBrace),
    );
    sequence![symbol(Equal), constructor, bindings].map(|(_, constructor, bindings)| {
        TypeBody::Definition {
            constructor,
            bindings,
        }
    })
}

fn binding(expr: Rule<Expr>, ty: Rule<Type>) -> Rule<ModuleItem> {
    let declaration =
        sequence![symbol(Symbol::Colon), ty.clone()].map(|(_, ty)| BindingBody::Declaration(ty));
    let definition =
        sequence![symbol(Symbol::Equal), expr].map(|(_, expr)| BindingBody::Definition(expr));
    sequence![
        identifier(),
        optional(type_parameters(ty)),
        choice([declaration, definition]),
    ]
    .map(|(name, parameters, body)| ModuleItem::Binding {
        name,
        parameters,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::body;
    use crate::input::StrInput;
    use crate::ito::Cursor;
    use crate::ito::lexer::{Lexer, Symbol};
    use crate::ito::parser::rule::{sequence, symbol};
    use crate::syntax::{Attributed, Identifier, Module, ModuleItem};

    #[test]
    fn empty_body_leaves_the_closing_brace_unread() {
        let braced = sequence![
            symbol(Symbol::OpenBrace),
            body(),
            symbol(Symbol::CloseBrace)
        ];
        let parsed = braced
            .apply(&mut Lexer::new(&mut StrInput::new("{}")))
            .unwrap();
        assert_eq!(
            parsed,
            (
                Cursor::default(),
                Module { items: vec![] },
                Cursor::default().advanced(['{'])
            )
        );
    }

    #[test]
    fn invalid_braced_body_reports_expectations_at_the_failed_token() {
        let rule = sequence![
            symbol(Symbol::OpenBrace),
            body(),
            symbol(Symbol::CloseBrace)
        ];
        for (text, diagnostic) in [
            ("{ )", "expected } at line 1, column 3"),
            ("{ type )", "expected an identifier at line 1, column 8"),
        ] {
            let error = rule
                .apply(&mut Lexer::new(&mut StrInput::new(text)))
                .unwrap_err();
            assert_eq!(error.to_string(), diagnostic);
        }
    }

    #[test]
    fn body_stops_before_a_closing_brace_with_leading_trivia() {
        let text = "type Canvas:{}// trailing\n}";
        let rule = sequence![body(), symbol(Symbol::CloseBrace)];
        let parsed = rule
            .apply(&mut Lexer::new(&mut StrInput::new(text)))
            .unwrap();
        assert_eq!(
            parsed,
            (
                Module {
                    items: vec![Attributed {
                        attributes: vec![],
                        item: ModuleItem::TypeDeclaration {
                            name: Identifier::new("Canvas")
                                .unwrap()
                                .with_cursor(Cursor::default().advanced("type ".chars())),
                            parameters: None,
                            constructor: None,
                            members: vec![],
                        },
                    }],
                },
                Cursor::default().advanced("type Canvas:{}// trailing\n".chars())
            )
        );
    }
}
