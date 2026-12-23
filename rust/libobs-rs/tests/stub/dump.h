/* Runs the parsers and writes down everything they produce, through the structures and
 * inline functions that C code sees. Included twice: once with the replaced functions
 * renamed, once with their real names. */

#include <callback/decl.h>
#include <util/cf-parser.h>

static void dump_token(struct dstr *out, const struct cf_token *token)
{
	dstr_catf(out, "%d [%.*s]", (int)token->type, (int)token->str.len, token->str.array ? token->str.array : "");
	dstr_catf(out, " from [%.*s]\n", (int)token->unmerged_str.len,
		  token->unmerged_str.array ? token->unmerged_str.array : "");
}

static void dump_errors(struct dstr *out, struct error_data *errors)
{
	char *text = error_data_buildstring(errors);
	dstr_catf(out, "%d errors, %d warnings\n%s", (int)error_data_type_count(errors, LEX_ERROR),
		  (int)error_data_type_count(errors, LEX_WARNING), text ? text : "(null)");
	bfree(text);
}

/* Walks through the tokens the way the effect parser does. */
static void dump_walk(struct dstr *out, struct cf_parser *parser)
{
	while (parser->cur_token && parser->cur_token->type != CFTOKEN_NONE) {
		char *name = NULL;
		int result = PARSE_SUCCESS;
		if (cf_token_is(parser, "{") || cf_token_is(parser, "(")) {
			char close = *parser->cur_token->str.array == '{' ? '}' : ')';
			dstr_catf(out, "pair %d\n", cf_pass_pair(parser, *parser->cur_token->str.array, close));
			if (!parser->cur_token || parser->cur_token->type == CFTOKEN_NONE) {
				break;
			}
		} else if (cf_token_is(parser, "foo")) {
			result = cf_next_name(parser, &name, "name", ";");
			dstr_catf(out, "name %d %s\n", result, name ? name : "(null)");
			bfree(name);
		} else if (cf_token_is(parser, "bar")) {
			result = cf_next_token_should_be(parser, ",", ";", NULL);
			dstr_catf(out, "comma %d\n", result);
		}
		if (result == PARSE_EOF || !cf_next_valid_token(parser)) {
			break;
		}
	}
}

char *DUMP(parse)(const char *text, const char *file, const char *include_dir)
{
	struct cf_parser parser;
	struct dstr out = {0};
	struct cf_def def;
	struct cf_token end = {0};

	cf_parser_init(&parser);
	if (include_dir) {
		cf_preprocessor_add_sys_include_dir(&parser.pp, include_dir);
	}
	cf_def_init(&def);
	strref_set(&def.name.str, "PREDEFINED", 10);
	strref_set(&def.name.unmerged_str, "PREDEFINED", 10);
	/* The effect parser leaves this out, which crashes C if the name is used as a value. */
	if (include_dir || *text != '!') {
		cf_def_addtoken(&def, &end);
	}
	cf_preprocessor_add_def(&parser.pp, &def);

	dstr_catf(&out, "parsed %d\n", cf_parser_parse(&parser, text, file));
	dstr_catf(&out, "unexpected end %d\n", parser.lex.unexpected_eof);
	for (size_t i = 0; i < parser.lex.tokens.num; i++) {
		dump_token(&out, parser.lex.tokens.array + i);
	}
	dstr_cat(&out, "preprocessed\n");
	for (size_t i = 0; i < parser.pp.tokens.num; i++) {
		dump_token(&out, parser.pp.tokens.array + i);
	}
	dump_walk(&out, &parser);
	dump_errors(&out, &parser.error_list);
	cf_parser_free(&parser);
	return out.array;
}

char *DUMP(decl)(const char *text)
{
	struct decl_info decl = {0};
	struct dstr out = {0};
	bool parsed = parse_decl_string(&decl, text);

	dstr_catf(&out, "%d %s\n", parsed, decl.name ? decl.name : "(null)");
	if (parsed) {
		dstr_catf(&out, "%d\n", decl.decl_string == text);
	}
	for (size_t i = 0; i < decl.params.num; i++) {
		struct decl_param *param = decl.params.array + i;
		dstr_catf(&out, "%d %u %s\n", (int)param->type, param->flags, param->name);
	}
	decl_info_free(&decl);
	return out.array;
}

char *DUMP(tokens)(const char *text, bool ignore_whitespace)
{
	struct lexer lexer;
	struct base_token token = {0};
	struct dstr out = {0};

	lexer_init(&lexer);
	lexer_start(&lexer, text);
	while (lexer_getbasetoken(&lexer, &token, ignore_whitespace ? IGNORE_WHITESPACE : PARSE_WHITESPACE)) {
		uint32_t row = 0, column = 0;
		lexer_getstroffset(&lexer, token.text.array, &row, &column);
		dstr_catf(&out, "%d %d [%.*s] %u:%u\n", (int)token.type, token.passed_whitespace, (int)token.text.len,
			  token.text.array, row, column);
	}
	dstr_catf(&out, "end %d\n", (int)(lexer.offset - lexer.text));
	lexer_free(&lexer);
	return out.array;
}
