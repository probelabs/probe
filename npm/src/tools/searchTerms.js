// Match the CLI's filter fields (src/search/filters.rs). A Rust namespace
// separator is part of an identifier, even when its owner is named File.
const filter = /^[+-]?(?:caller|file|path|filename|ext|extension|type|dir|directory|lang|language):(?!:)/iu;

// Preserve quoted strings, including escaped quotes and an unfinished last
// quote. Leave grouping, empty call parentheses and whitespace in place.
// Keep a nonempty, single-token call together for the usual literal fallback.
const terms = /"(?:\\[\s\S]|[^"\\])*(?:"|\\?$)|(?:AND|OR|NOT|[+-])(?=\()|[^\s"()]+(?:\([^\s"()]+\))?/giu;

// Delegation shares its question with the CLI fallback. Quoting an identifier
// can turn the question into a literal lookup, punctuation included.
export function isProseQuestion(query) {
	if (typeof query !== 'string') return false;
	const text = query.trim();
	const words = text.split(/\s+/u);
	if (words.length < 2 || (words.length === 2 && !text.endsWith('?'))) return false;
	const interrogative = /^(?:where|how|why|when|which|what|does|can|is)$/iu;
	if (words.length === 2 && (!interrogative.test(words[0]) || words[1] === '?')) return false;
	if (!text.endsWith('?') && !interrogative.test(words[0])) {
		// A follow-up instruction may come after the question.
		const end = words.findIndex(word => word.endsWith('?'));
		if (end < 0 || /(?:^|\s)['‘]/u.test(text) ||
			!words.slice(0, end).some(word => interrogative.test(word))) return false;
	}
	// Operators inside a quoted phrase are literal text.
	return !(text.match(terms) ?? []).some(token => !token.startsWith('"') && (
		filter.test(token) || /^(?:AND|OR|NOT)$/u.test(token) || /^[+-](?!-|\d)/u.test(token) || token.includes('|')
	));
}

/**
 * Auto-quote search query terms that contain mixed case or underscores.
 * Unquoted camelCase like "limitDRL" gets split by stemming into "limit" + "DRL".
 * This wraps such terms in quotes so they match as literal strings.
 *
 * Examples:
 *   "limitDRL limitRedis"    → '"limitDRL" "limitRedis"'
 *   "ThrottleRetryLimit"     → '"ThrottleRetryLimit"'
 *   "allowed_ips"            → '"allowed_ips"'
 *   "rate limit"             → 'rate limit'  (no change, all lowercase)
 *   '"already quoted"'       → '"already quoted"'  (no change)
 *   'foo AND bar'            → 'foo AND bar'  (operators preserved)
 */
export function autoQuoteSearchTerms(query) {
	if (!query || typeof query !== 'string' || isProseQuestion(query)) return query;

	return query.replace(terms, token => {
		if (token.startsWith('"') || filter.test(token)) return token;
		// A compact list of alternatives must not become one literal string.
		if (/^[\p{L}\p{N}_]+(?:\|[\p{L}\p{N}_]+)+$/u.test(token)) {
			return token.split('|').map(quoteOperand).join('|');
		}
		// A mixed expression is explicit syntax. Leave interpretation to the CLI.
		if (token.includes('|')) return token;
		return quoteOperand(token);
	});
}

function quoteOperand(token) {
	if (!/_|[a-z][A-Z]|[A-Z]{2}[a-z]/u.test(token)) return token;
	const prefix = /^[+-]/u.test(token) ? token[0] : '';
	return prefix + JSON.stringify(token.slice(prefix.length));
}
