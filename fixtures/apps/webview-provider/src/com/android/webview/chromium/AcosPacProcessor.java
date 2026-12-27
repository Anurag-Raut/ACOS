package com.android.webview.chromium;

import android.net.Network;
import android.webkit.PacProcessor;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/** Evaluates the PAC script subset used by FindProxyForURL. */
final class AcosPacProcessor implements PacProcessor {
    private volatile String mScript;
    private volatile Network mNetwork;
    private volatile boolean mReleased;

    boolean isReleased() {
        return mReleased;
    }

    @Override
    public boolean setProxyScript(String script) {
        if (mReleased) {
            throw new IllegalStateException("PacProcessor is released");
        }
        if (script == null) {
            return false;
        }
        mScript = script;
        return true;
    }

    @Override
    public String findProxyForUrl(String url) {
        if (mReleased) {
            throw new IllegalStateException("PacProcessor is released");
        }
        String script = mScript;
        if (script == null) {
            return null;
        }
        String host = "";
        int scheme = url.indexOf("://");
        if (scheme >= 0) {
            String rest = url.substring(scheme + 3);
            int slash = rest.indexOf('/');
            host = slash >= 0 ? rest.substring(0, slash) : rest;
            int at = host.lastIndexOf('@');
            if (at >= 0) {
                host = host.substring(at + 1);
            }
            if (host.startsWith("[")) {
                int end = host.indexOf(']');
                if (end > 0) {
                    host = host.substring(1, end);
                }
            } else {
                int colon = host.indexOf(':');
                if (colon >= 0) {
                    host = host.substring(0, colon);
                }
            }
        }
        Interpreter interp = new Interpreter(script, url, host);
        Object result = interp.run();
        if (result == null || result == Interpreter.UNDEFINED) {
            return null;
        }
        return String.valueOf(result);
    }

    @Override
    public void release() {
        mReleased = true;
        mScript = null;
        mNetwork = null;
    }

    @Override
    public void setNetwork(Network network) {
        if (mReleased) {
            throw new IllegalStateException("PacProcessor is released");
        }
        mNetwork = network;
    }

    @Override
    public Network getNetwork() {
        return mNetwork;
    }

    private static final class ReturnSignal extends RuntimeException {
        final Object value;

        ReturnSignal(Object value) {
            super(null, null, false, false);
            this.value = value;
        }
    }

    private static final class UnsupportedScript extends RuntimeException {
        UnsupportedScript(String message) {
            super(message);
        }
    }

    private static final class Interpreter {
        static final Object UNDEFINED = new Object();

        private final String mScript;
        private final String mUrl;
        private final String mHost;
        private final Map<String, Object> mVars = new HashMap<>();
        private List<Token> mTokens;
        private int mPos;

        Interpreter(String script, String url, String host) {
            mScript = script;
            mUrl = url;
            mHost = host;
        }

        Object run() {
            String body = functionBody(mScript, "FindProxyForURL");
            if (body == null) {
                throw new UnsupportedScript("missing FindProxyForURL");
            }
            mTokens = tokenize(body);
            mPos = 0;
            try {
                while (mPos < mTokens.size()) {
                    statement();
                }
            } catch (ReturnSignal signal) {
                return signal.value;
            }
            return UNDEFINED;
        }

        private static String functionBody(String script, String name) {
            int idx = 0;
            while (true) {
                int found = script.indexOf(name, idx);
                if (found < 0) {
                    return null;
                }
                int cursor = found + name.length();
                cursor = skipSpace(script, cursor);
                if (cursor >= script.length() || script.charAt(cursor) != '(') {
                    idx = found + name.length();
                    continue;
                }
                int close = script.indexOf(')', cursor);
                if (close < 0) {
                    return null;
                }
                cursor = skipSpace(script, close + 1);
                if (cursor >= script.length() || script.charAt(cursor) != '{') {
                    idx = found + name.length();
                    continue;
                }
                int depth = 0;
                int start = cursor + 1;
                for (int i = cursor; i < script.length(); i++) {
                    char c = script.charAt(i);
                    if (c == '"' || c == '\'') {
                        char quote = c;
                        i++;
                        while (i < script.length() && script.charAt(i) != quote) {
                            if (script.charAt(i) == '\\') {
                                i++;
                            }
                            i++;
                        }
                    } else if (c == '{') {
                        depth++;
                    } else if (c == '}') {
                        depth--;
                        if (depth == 0) {
                            return script.substring(start, i);
                        }
                    }
                }
                return null;
            }
        }

        private static int skipSpace(String s, int i) {
            while (i < s.length() && Character.isWhitespace(s.charAt(i))) {
                i++;
            }
            return i;
        }

        private static final int TOK_IDENT = 1;
        private static final int TOK_STRING = 2;
        private static final int TOK_NUMBER = 3;
        private static final int TOK_PUNCT = 4;
        private static final int TOK_EOF = 5;

        private static final class Token {
            final int kind;
            final String text;
            final double number;

            Token(int kind, String text, double number) {
                this.kind = kind;
                this.text = text;
                this.number = number;
            }
        }

        private static List<Token> tokenize(String body) {
            List<Token> out = new ArrayList<>();
            int i = 0;
            while (i < body.length()) {
                char c = body.charAt(i);
                if (Character.isWhitespace(c)) {
                    i++;
                } else if (c == '/' && i + 1 < body.length() && body.charAt(i + 1) == '/') {
                    while (i < body.length() && body.charAt(i) != '\n') {
                        i++;
                    }
                } else if (c == '/' && i + 1 < body.length() && body.charAt(i + 1) == '*') {
                    int end = body.indexOf("*/", i + 2);
                    if (end < 0) {
                        throw new UnsupportedScript("unterminated comment");
                    }
                    i = end + 2;
                } else if (c == '"' || c == '\'') {
                    StringBuilder sb = new StringBuilder();
                    char quote = c;
                    i++;
                    boolean closed = false;
                    while (i < body.length()) {
                        char ch = body.charAt(i++);
                        if (ch == quote) {
                            closed = true;
                            break;
                        }
                        if (ch == '\\' && i < body.length()) {
                            char esc = body.charAt(i++);
                            switch (esc) {
                                case 'n': sb.append('\n'); break;
                                case 'r': sb.append('\r'); break;
                                case 't': sb.append('\t'); break;
                                case '\\': sb.append('\\'); break;
                                case '"': sb.append('"'); break;
                                case '\'': sb.append('\''); break;
                                case 'x':
                                    sb.append((char) Integer.parseInt(
                                            body.substring(i, i + 2), 16));
                                    i += 2;
                                    break;
                                case 'u':
                                    sb.append((char) Integer.parseInt(
                                            body.substring(i, i + 4), 16));
                                    i += 4;
                                    break;
                                default:
                                    sb.append(esc);
                            }
                        } else {
                            sb.append(ch);
                        }
                    }
                    if (!closed) {
                        throw new UnsupportedScript("unterminated string");
                    }
                    out.add(new Token(TOK_STRING, sb.toString(), 0));
                } else if (Character.isDigit(c)) {
                    int start = i;
                    while (i < body.length()
                            && (Character.isDigit(body.charAt(i))
                                    || body.charAt(i) == '.')) {
                        i++;
                    }
                    String text = body.substring(start, i);
                    out.add(new Token(TOK_NUMBER, text, Double.parseDouble(text)));
                } else if (Character.isJavaIdentifierStart(c)) {
                    int start = i;
                    while (i < body.length()
                            && Character.isJavaIdentifierPart(body.charAt(i))) {
                        i++;
                    }
                    out.add(new Token(TOK_IDENT, body.substring(start, i), 0));
                } else {
                    String two = i + 1 < body.length() ? body.substring(i, i + 2) : "";
                    if (two.equals("==") || two.equals("!=") || two.equals("<=")
                            || two.equals(">=") || two.equals("&&") || two.equals("||")
                            || two.equals("===") || two.equals("!==")
                            || two.equals("++") || two.equals("--")) {
                        out.add(new Token(TOK_PUNCT, two, 0));
                        i += 2;
                    } else {
                        out.add(new Token(TOK_PUNCT, String.valueOf(c), 0));
                        i++;
                    }
                }
            }
            out.add(new Token(TOK_EOF, "", 0));
            return out;
        }

        private Token peek() {
            return mTokens.get(mPos);
        }

        private Token next() {
            return mTokens.get(mPos++);
        }

        private boolean accept(String text) {
            if (peek().kind == TOK_PUNCT || peek().kind == TOK_IDENT) {
                if (peek().text.equals(text)) {
                    mPos++;
                    return true;
                }
            }
            return false;
        }

        private void expect(String text) {
            if (!accept(text)) {
                throw new UnsupportedScript("expected " + text + " but got " + peek().text);
            }
        }

        private void statement() {
            if (accept(";")) {
                return;
            }
            if (accept("{")) {
                while (!accept("}")) {
                    if (peek().kind == TOK_EOF) {
                        throw new UnsupportedScript("unterminated block");
                    }
                    statement();
                }
                return;
            }
            Token tok = peek();
            if (tok.kind == TOK_IDENT && "return".equals(tok.text)) {
                mPos++;
                if (accept(";")) {
                    throw new ReturnSignal(UNDEFINED);
                }
                Object value = expression();
                expect(";");
                throw new ReturnSignal(value);
            }
            if (tok.kind == TOK_IDENT && "if".equals(tok.text)) {
                mPos++;
                expect("(");
                Object cond = expression();
                expect(")");
                if (truthy(cond)) {
                    statement();
                    if (acceptElse()) {
                        skipStatement();
                    }
                } else {
                    skipStatement();
                    if (acceptElse()) {
                        statement();
                    }
                }
                return;
            }
            if (tok.kind == TOK_IDENT
                    && ("var".equals(tok.text) || "let".equals(tok.text)
                            || "const".equals(tok.text))) {
                mPos++;
                while (true) {
                    Token name = next();
                    if (name.kind != TOK_IDENT) {
                        throw new UnsupportedScript("bad variable declaration");
                    }
                    Object value = UNDEFINED;
                    if (accept("=")) {
                        value = expression();
                    }
                    mVars.put(name.text, value);
                    if (!accept(",")) {
                        break;
                    }
                }
                expect(";");
                return;
            }
            expression();
            expect(";");
        }

        private boolean acceptElse() {
            if (peek().kind == TOK_IDENT && "else".equals(peek().text)) {
                mPos++;
                return true;
            }
            return false;
        }

        private void skipStatement() {
            if (accept(";")) {
                return;
            }
            if (accept("{")) {
                int depth = 1;
                while (depth > 0) {
                    Token tok = next();
                    if (tok.kind == TOK_EOF) {
                        throw new UnsupportedScript("unterminated block");
                    }
                    if (tok.kind == TOK_PUNCT && "{".equals(tok.text)) {
                        depth++;
                    } else if (tok.kind == TOK_PUNCT && "}".equals(tok.text)) {
                        depth--;
                    }
                }
                return;
            }
            Token tok = peek();
            if (tok.kind == TOK_IDENT && "if".equals(tok.text)) {
                mPos++;
                expect("(");
                int depth = 1;
                while (depth > 0) {
                    Token inner = next();
                    if (inner.kind == TOK_EOF) {
                        throw new UnsupportedScript("unterminated condition");
                    }
                    if (inner.kind == TOK_PUNCT && "(".equals(inner.text)) {
                        depth++;
                    } else if (inner.kind == TOK_PUNCT && ")".equals(inner.text)) {
                        depth--;
                    }
                }
                skipStatement();
                if (acceptElse()) {
                    skipStatement();
                }
                return;
            }
            int depth = 0;
            while (true) {
                Token inner = next();
                if (inner.kind == TOK_EOF) {
                    throw new UnsupportedScript("unterminated statement");
                }
                if (inner.kind == TOK_PUNCT && "(".equals(inner.text)) {
                    depth++;
                } else if (inner.kind == TOK_PUNCT && ")".equals(inner.text)) {
                    depth--;
                } else if (depth == 0 && inner.kind == TOK_PUNCT
                        && ";".equals(inner.text)) {
                    return;
                }
            }
        }

        private Object expression() {
            return logicalOr();
        }

        private Object logicalOr() {
            Object left = logicalAnd();
            while (accept("||")) {
                Object right = logicalAnd();
                left = truthy(left) ? left : right;
            }
            return left;
        }

        private Object logicalAnd() {
            Object left = equality();
            while (accept("&&")) {
                Object right = equality();
                left = truthy(left) ? right : left;
            }
            return left;
        }

        private Object equality() {
            Object left = relational();
            while (true) {
                if (accept("===") || accept("==")) {
                    Object right = relational();
                    left = equal(left, right);
                } else if (accept("!==") || accept("!=")) {
                    Object right = relational();
                    left = !equal(left, right);
                } else {
                    return left;
                }
            }
        }

        private Object relational() {
            Object left = additive();
            while (true) {
                if (accept("<")) {
                    left = compare(left, additive()) < 0;
                } else if (accept("<=")) {
                    left = compare(left, additive()) <= 0;
                } else if (accept(">")) {
                    left = compare(left, additive()) > 0;
                } else if (accept(">=")) {
                    left = compare(left, additive()) >= 0;
                } else {
                    return left;
                }
            }
        }

        private Object additive() {
            Object left = unary();
            while (accept("+")) {
                Object right = unary();
                if (left instanceof Number && right instanceof Number) {
                    left = ((Number) left).doubleValue() + ((Number) right).doubleValue();
                } else {
                    left = stringify(left) + stringify(right);
                }
            }
            return left;
        }

        private Object unary() {
            if (accept("!")) {
                return !truthy(unary());
            }
            if (accept("-")) {
                Object v = unary();
                if (v instanceof Number) {
                    return -((Number) v).doubleValue();
                }
                return Double.NaN;
            }
            return primary();
        }

        private Object primary() {
            Token tok = next();
            if (tok.kind == TOK_STRING) {
                return tok.text;
            }
            if (tok.kind == TOK_NUMBER) {
                return tok.number;
            }
            if (tok.kind == TOK_PUNCT && "(".equals(tok.text)) {
                Object value = expression();
                expect(")");
                return value;
            }
            if (tok.kind == TOK_IDENT) {
                String name = tok.text;
                if ("true".equals(name)) {
                    return Boolean.TRUE;
                }
                if ("false".equals(name)) {
                    return Boolean.FALSE;
                }
                if ("null".equals(name)) {
                    return null;
                }
                if (accept("(")) {
                    List<Object> args = new ArrayList<>();
                    if (!accept(")")) {
                        while (true) {
                            args.add(expression());
                            if (accept(")")) {
                                break;
                            }
                            expect(",");
                        }
                    }
                    return call(name, args);
                }
                if ("url".equals(name)) {
                    return mUrl;
                }
                if ("host".equals(name)) {
                    return mHost;
                }
                Object value = mVars.get(name);
                return value == null ? UNDEFINED : value;
            }
            throw new UnsupportedScript("unexpected token " + tok.text);
        }

        private Object call(String name, List<Object> args) {
            switch (name) {
                case "isPlainHostName":
                    return args.size() == 1 && stringify(args.get(0)).indexOf('.') < 0;
                case "dnsDomainIs": {
                    if (args.size() != 2) {
                        return false;
                    }
                    String host = stringify(args.get(0));
                    String domain = stringify(args.get(1));
                    return host.endsWith(domain);
                }
                case "localHostOrDomainIs": {
                    if (args.size() != 2) {
                        return false;
                    }
                    String host = stringify(args.get(0));
                    String hostdom = stringify(args.get(1));
                    return host.equals(hostdom) || hostdom.startsWith(host + ".");
                }
                case "shExpMatch": {
                    if (args.size() != 2) {
                        return false;
                    }
                    String pattern = stringify(args.get(1))
                            .replace(".", "\\.")
                            .replace("?", ".")
                            .replace("*", ".*");
                    return stringify(args.get(0)).matches(pattern);
                }
                case "dnsDomainLevels": {
                    if (args.size() != 1) {
                        return 0;
                    }
                    String host = stringify(args.get(0));
                    int levels = 0;
                    for (int i = 0; i < host.length(); i++) {
                        if (host.charAt(i) == '.') {
                            levels++;
                        }
                    }
                    return (double) levels;
                }
                case "weekdayRange":
                case "dateRange":
                case "timeRange":
                    return true;
                case "dnsResolve":
                case "isResolvable": {
                    if (args.isEmpty()) {
                        return false;
                    }
                    try {
                        InetAddress address =
                                InetAddress.getByName(stringify(args.get(0)));
                        if ("isResolvable".equals(name)) {
                            return true;
                        }
                        return address.getHostAddress();
                    } catch (Exception e) {
                        return "isResolvable".equals(name) ? false : null;
                    }
                }
                default:
                    throw new UnsupportedScript("unsupported function " + name);
            }
        }

        private static boolean truthy(Object value) {
            if (value == null || value == UNDEFINED) {
                return false;
            }
            if (value instanceof Boolean) {
                return (Boolean) value;
            }
            if (value instanceof Number) {
                double d = ((Number) value).doubleValue();
                return d != 0 && !Double.isNaN(d);
            }
            return !String.valueOf(value).isEmpty();
        }

        private static boolean equal(Object a, Object b) {
            boolean an = a == null || a == UNDEFINED;
            boolean bn = b == null || b == UNDEFINED;
            if (an || bn) {
                return an && bn;
            }
            if (a instanceof Number && b instanceof Number) {
                return ((Number) a).doubleValue() == ((Number) b).doubleValue();
            }
            if (a instanceof Boolean || b instanceof Boolean) {
                return truthy(a) == truthy(b);
            }
            return stringify(a).equals(stringify(b));
        }

        private static int compare(Object a, Object b) {
            if (a instanceof Number && b instanceof Number) {
                return Double.compare(
                        ((Number) a).doubleValue(), ((Number) b).doubleValue());
            }
            return stringify(a).compareTo(stringify(b));
        }

        private static String stringify(Object value) {
            if (value == null || value == UNDEFINED) {
                return "";
            }
            if (value instanceof Number) {
                double d = ((Number) value).doubleValue();
                if (d == Math.rint(d) && !Double.isInfinite(d)) {
                    return Long.toString((long) d);
                }
            }
            return String.valueOf(value);
        }
    }
}
