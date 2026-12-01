use super::attribute::attributed;
use super::expr::{binding_definition, expr, parameter};
use super::identifier::{identifier, qualified_name};
use super::rule::{Rule, choice, keyword, list, optional, recursive, repeated, sequence, symbol};
use super::types::{contract_ref, ty, type_arguments, type_parameters};
use super::util::delimited;
use crate::ito::lexer::Symbol;
use crate::syntax::{
    Attributed, BindingBody, BindingDefinition, Module, ModuleItem, Parameter, Type, TypeMember,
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
    recursive(|body| {
        repeated(attributed(choice([
            module_item(body),
            alias(),
            type_item(),
            contract(),
            implementation(),
            binding(),
        ])))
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

fn alias() -> Rule<ModuleItem> {
    sequence![
        keyword("alias"),
        identifier(),
        optional(type_parameters()),
        symbol(Symbol::Equal),
        qualified_name(),
        optional(type_arguments(ty())),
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

fn type_item() -> Rule<ModuleItem> {
    sequence![
        keyword("type"),
        identifier(),
        optional(type_parameters()),
        choice([type_declaration(), type_definition()]),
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

fn contract() -> Rule<ModuleItem> {
    sequence![
        keyword("contract"),
        identifier(),
        optional(type_parameters()),
        symbol(Symbol::Colon),
        ty(),
    ]
    .map(|(_, name, parameters, _, result)| ModuleItem::Contract {
        name,
        parameters,
        result,
    })
}

fn implementation() -> Rule<ModuleItem> {
    sequence![
        keyword("impl"),
        optional(type_parameters()),
        ty(),
        symbol(Symbol::Colon),
        contract_ref(),
        optional(sequence![symbol(Symbol::Equal), expr()]),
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

fn type_declaration() -> Rule<TypeBody> {
    use Symbol::{CloseBrace, CloseBracket, Colon, Comma, OpenBrace, OpenBracket};

    let constructor = list(
        symbol(OpenBracket),
        attributed(ty()),
        symbol(Comma),
        symbol(CloseBracket),
    );
    let members = list(
        symbol(OpenBrace),
        attributed(type_member()),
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

fn type_member() -> Rule<TypeMember> {
    sequence![
        identifier(),
        optional(type_parameters()),
        symbol(Symbol::Colon),
        ty(),
    ]
    .map(|(name, parameters, _, ty)| TypeMember {
        name,
        parameters,
        ty,
    })
}

fn type_definition() -> Rule<TypeBody> {
    use Symbol::{CloseBrace, CloseBracket, Comma, Equal, OpenBrace, OpenBracket};

    let constructor = list(
        symbol(OpenBracket),
        attributed(parameter()),
        symbol(Comma),
        symbol(CloseBracket),
    );
    let bindings = delimited(
        symbol(OpenBrace),
        repeated(attributed(binding_definition(expr()))),
        symbol(CloseBrace),
    );
    sequence![symbol(Equal), constructor, bindings].map(|(_, constructor, bindings)| {
        TypeBody::Definition {
            constructor,
            bindings,
        }
    })
}

fn binding() -> Rule<ModuleItem> {
    let declaration =
        sequence![symbol(Symbol::Colon), ty()].map(|(_, ty)| BindingBody::Declaration(ty));
    let definition =
        sequence![symbol(Symbol::Equal), expr()].map(|(_, expr)| BindingBody::Definition(expr));
    sequence![
        identifier(),
        optional(type_parameters()),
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
