/*
 * WMOS Embedded Pure-Integer SQL Relational Database Engine (user/oss_busybox_sql.c)
 *
 * Standalone ISO C99 pure-integer relational database supporting:
 *   - CREATE TABLE <name> (<col> INT|TEXT, ...)
 *   - INSERT INTO <name> VALUES (<int|'text'>, ...)
 *   - SELECT <*|cols|COUNT(*)|SUM(col)|MIN(col)|MAX(col)> FROM <name>
 *       [WHERE <col> <op> <val>] [ORDER BY <col> [ASC|DESC]]
 *   - UPDATE <name> SET <col> = <val> [WHERE <col> <op> <val>]
 *   - DELETE FROM <name> [WHERE <col> <op> <val>]
 *   - Persistent 4096-byte binary page file I/O with FNV-1a page checksums
 *
 * Compiles cleanly with baseline x86-64-v1 `musl-gcc -static -no-pie` and host ISO C99 gcc.
 */

#include <ctype.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define DB_PAGE_SIZE        4096U
#define DB_MAX_TABLES       8
#define DB_MAX_COLS         8
#define DB_MAX_ROWS         64
#define DB_MAX_NAME_LEN     32
#define DB_MAX_TEXT_LEN     48
#define DB_MAX_TOKENS       64
#define DB_MAGIC_LEN        8
#define DB_PAGE_MAGIC       "WMDB0001"

typedef enum {
    COL_INT  = 1,
    COL_TEXT = 2
} ColType;

typedef enum {
    OP_NONE = 0,
    OP_EQ,
    OP_NE,
    OP_LT,
    OP_LE,
    OP_GT,
    OP_GE
} CmpOp;

typedef enum {
    AGG_NONE  = 0,
    AGG_COUNT = 1,
    AGG_SUM   = 2,
    AGG_MIN   = 3,
    AGG_MAX   = 4
} AggKind;

typedef struct {
    ColType type;
    int64_t int_val;
    char    text_val[DB_MAX_TEXT_LEN];
} SqlValue;

typedef struct {
    char    name[DB_MAX_NAME_LEN];
    ColType type;
} ColumnDef;

typedef struct {
    int      alive;
    SqlValue cells[DB_MAX_COLS];
} RowRecord;

typedef struct {
    int       used;
    char      name[DB_MAX_NAME_LEN];
    int       col_count;
    ColumnDef cols[DB_MAX_COLS];
    int       row_count;
    RowRecord rows[DB_MAX_ROWS];
} Table;

typedef struct {
    int   table_count;
    Table tables[DB_MAX_TABLES];
} DbEngine;

typedef struct {
    int      ok;
    int      is_aggregate;
    int64_t  agg_value;
    int      affected_rows;
    int      col_count;
    char     col_names[DB_MAX_COLS][DB_MAX_NAME_LEN];
    int      row_count;
    SqlValue rows[DB_MAX_ROWS][DB_MAX_COLS];
} QueryResult;

typedef enum {
    TOK_EOF = 0,
    TOK_IDENT,
    TOK_INT,
    TOK_STR,
    TOK_LPAREN,
    TOK_RPAREN,
    TOK_COMMA,
    TOK_STAR,
    TOK_OP,
    TOK_SEMI
} TokKind;

typedef struct {
    TokKind kind;
    char    text[DB_MAX_TEXT_LEN];
    int64_t int_val;
} Token;

typedef struct {
    Token items[DB_MAX_TOKENS];
    int   count;
    int   pos;
} TokenStream;

/* ============================================================================
 * Portable little-endian encoding, string helpers & FNV-1a checksum
 * ============================================================================ */

static void copy_str(char *dst, size_t cap, const char *src) {
    size_t i = 0;
    if (cap == 0) {
        return;
    }
    while (i + 1 < cap && src[i] != '\0') {
        dst[i] = src[i];
        i++;
    }
    dst[i] = '\0';
}

static int eq_ci(const char *a, const char *b) {
    while (*a != '\0' && *b != '\0') {
        int ca = toupper((unsigned char)*a);
        int cb = toupper((unsigned char)*b);
        if (ca != cb) {
            return 0;
        }
        a++;
        b++;
    }
    return (*a == '\0' && *b == '\0');
}

static uint32_t fnv1a_32(const uint8_t *data, size_t len) {
    uint32_t hash = 2166136261U;
    size_t i;
    for (i = 0; i < len; i++) {
        hash ^= (uint32_t)data[i];
        hash *= 16777619U;
    }
    return hash;
}

static void put_u32_le(uint8_t *dst, uint32_t v) {
    dst[0] = (uint8_t)(v & 0xFFU);
    dst[1] = (uint8_t)((v >> 8) & 0xFFU);
    dst[2] = (uint8_t)((v >> 16) & 0xFFU);
    dst[3] = (uint8_t)((v >> 24) & 0xFFU);
}

static uint32_t get_u32_le(const uint8_t *src) {
    return ((uint32_t)src[0])
         | ((uint32_t)src[1] << 8)
         | ((uint32_t)src[2] << 16)
         | ((uint32_t)src[3] << 24);
}

static void put_i64_le(uint8_t *dst, int64_t v) {
    uint64_t u = (uint64_t)v;
    int i;
    for (i = 0; i < 8; i++) {
        dst[i] = (uint8_t)((u >> (i * 8)) & 0xFFU);
    }
}

static int64_t get_i64_le(const uint8_t *src) {
    uint64_t u = 0;
    int i;
    for (i = 0; i < 8; i++) {
        u |= ((uint64_t)src[i]) << (i * 8);
    }
    return (int64_t)u;
}

/* ============================================================================
 * SQL Lexer
 * ============================================================================ */

static int sql_tokenize(const char *sql, TokenStream *ts) {
    const char *p = sql;
    ts->count = 0;
    ts->pos = 0;

    while (*p != '\0') {
        Token tok;
        memset(&tok, 0, sizeof(tok));

        while (*p != '\0' && isspace((unsigned char)*p)) {
            p++;
        }
        if (*p == '\0') {
            break;
        }
        if (ts->count >= DB_MAX_TOKENS - 1) {
            return -1;
        }

        if (*p == '(') {
            tok.kind = TOK_LPAREN;
            tok.text[0] = '(';
            p++;
        } else if (*p == ')') {
            tok.kind = TOK_RPAREN;
            tok.text[0] = ')';
            p++;
        } else if (*p == ',') {
            tok.kind = TOK_COMMA;
            tok.text[0] = ',';
            p++;
        } else if (*p == '*') {
            tok.kind = TOK_STAR;
            tok.text[0] = '*';
            p++;
        } else if (*p == ';') {
            tok.kind = TOK_SEMI;
            tok.text[0] = ';';
            p++;
        } else if (*p == '=' || *p == '!' || *p == '<' || *p == '>') {
            tok.kind = TOK_OP;
            tok.text[0] = *p++;
            if ((*p == '=' || (tok.text[0] == '<' && *p == '>'))) {
                tok.text[1] = *p++;
            }
        } else if (*p == '\'') {
            size_t len = 0;
            tok.kind = TOK_STR;
            p++;
            while (*p != '\0' && *p != '\'') {
                if (len + 1 < sizeof(tok.text)) {
                    tok.text[len++] = *p;
                }
                p++;
            }
            if (*p != '\'') {
                return -1;
            }
            p++;
            tok.text[len] = '\0';
        } else if (isdigit((unsigned char)*p) || (*p == '-' && isdigit((unsigned char)p[1]))) {
            int neg = 0;
            int64_t val = 0;
            size_t len = 0;
            tok.kind = TOK_INT;
            if (*p == '-') {
                neg = 1;
                if (len + 1 < sizeof(tok.text)) {
                    tok.text[len++] = *p;
                }
                p++;
            }
            while (isdigit((unsigned char)*p)) {
                val = val * 10 + (int64_t)(*p - '0');
                if (len + 1 < sizeof(tok.text)) {
                    tok.text[len++] = *p;
                }
                p++;
            }
            tok.text[len] = '\0';
            tok.int_val = neg ? -val : val;
        } else if (isalpha((unsigned char)*p) || *p == '_') {
            size_t len = 0;
            tok.kind = TOK_IDENT;
            while (isalnum((unsigned char)*p) || *p == '_') {
                if (len + 1 < sizeof(tok.text)) {
                    tok.text[len++] = *p;
                }
                p++;
            }
            tok.text[len] = '\0';
        } else {
            return -1;
        }

        ts->items[ts->count++] = tok;
    }

    ts->items[ts->count].kind = TOK_EOF;
    return 0;
}

static const Token *ts_peek(const TokenStream *ts) {
    if (ts->pos >= ts->count) {
        return &ts->items[ts->count];
    }
    return &ts->items[ts->pos];
}

static const Token *ts_next(TokenStream *ts) {
    const Token *t = ts_peek(ts);
    if (ts->pos < ts->count) {
        ts->pos++;
    }
    return t;
}

static int ts_accept_kw(TokenStream *ts, const char *kw) {
    const Token *t = ts_peek(ts);
    if (t->kind == TOK_IDENT && eq_ci(t->text, kw)) {
        ts->pos++;
        return 1;
    }
    return 0;
}

/* ============================================================================
 * Relational Storage, Predicates & Ordering
 * ============================================================================ */

static void db_init(DbEngine *db) {
    memset(db, 0, sizeof(*db));
}

static Table *db_find_table(DbEngine *db, const char *name) {
    int i;
    for (i = 0; i < db->table_count; i++) {
        if (db->tables[i].used && eq_ci(db->tables[i].name, name)) {
            return &db->tables[i];
        }
    }
    return NULL;
}

static int table_find_col(const Table *tbl, const char *name) {
    int i;
    for (i = 0; i < tbl->col_count; i++) {
        if (eq_ci(tbl->cols[i].name, name)) {
            return i;
        }
    }
    return -1;
}

static CmpOp parse_cmp_op(const char *s) {
    if (strcmp(s, "=") == 0)  return OP_EQ;
    if (strcmp(s, "!=") == 0 || strcmp(s, "<>") == 0) return OP_NE;
    if (strcmp(s, "<") == 0)  return OP_LT;
    if (strcmp(s, "<=") == 0) return OP_LE;
    if (strcmp(s, ">") == 0)  return OP_GT;
    if (strcmp(s, ">=") == 0) return OP_GE;
    return OP_NONE;
}

static int compare_values(const SqlValue *a, const SqlValue *b) {
    if (a->type == COL_INT && b->type == COL_INT) {
        if (a->int_val < b->int_val) return -1;
        if (a->int_val > b->int_val) return 1;
        return 0;
    }
    return strcmp(a->text_val, b->text_val);
}

static int eval_where(const RowRecord *row, int col_idx, CmpOp op, const SqlValue *rhs) {
    int cmp;
    if (op == OP_NONE) {
        return 1;
    }
    cmp = compare_values(&row->cells[col_idx], rhs);
    switch (op) {
        case OP_EQ: return cmp == 0;
        case OP_NE: return cmp != 0;
        case OP_LT: return cmp < 0;
        case OP_LE: return cmp <= 0;
        case OP_GT: return cmp > 0;
        case OP_GE: return cmp >= 0;
        default:    return 0;
    }
}

static int parse_literal(TokenStream *ts, ColType expected, SqlValue *out) {
    const Token *t = ts_next(ts);
    memset(out, 0, sizeof(*out));
    if (expected == COL_INT && t->kind == TOK_INT) {
        out->type = COL_INT;
        out->int_val = t->int_val;
        return 0;
    }
    if (expected == COL_TEXT && t->kind == TOK_STR) {
        out->type = COL_TEXT;
        copy_str(out->text_val, sizeof(out->text_val), t->text);
        return 0;
    }
    return -1;
}

static int parse_optional_where(
    TokenStream *ts,
    const Table *tbl,
    int *out_col,
    CmpOp *out_op,
    SqlValue *out_val
) {
    const Token *col_tok;
    const Token *op_tok;
    int col_idx;
    CmpOp op;

    *out_col = -1;
    *out_op = OP_NONE;
    memset(out_val, 0, sizeof(*out_val));

    if (!ts_accept_kw(ts, "WHERE")) {
        return 0;
    }
    col_tok = ts_next(ts);
    if (col_tok->kind != TOK_IDENT) {
        return -1;
    }
    col_idx = table_find_col(tbl, col_tok->text);
    if (col_idx < 0) {
        return -1;
    }
    op_tok = ts_next(ts);
    if (op_tok->kind != TOK_OP) {
        return -1;
    }
    op = parse_cmp_op(op_tok->text);
    if (op == OP_NONE) {
        return -1;
    }
    if (parse_literal(ts, tbl->cols[col_idx].type, out_val) != 0) {
        return -1;
    }

    *out_col = col_idx;
    *out_op = op;
    return 0;
}

/* ============================================================================
 * SQL Statement Execution
 * ============================================================================ */

static int exec_create_table(DbEngine *db, TokenStream *ts, QueryResult *res) {
    const Token *name_tok;
    Table *tbl;

    if (!ts_accept_kw(ts, "TABLE")) {
        return -1;
    }
    name_tok = ts_next(ts);
    if (name_tok->kind != TOK_IDENT || db->table_count >= DB_MAX_TABLES) {
        return -1;
    }
    if (db_find_table(db, name_tok->text) != NULL) {
        return -1;
    }
    if (ts_next(ts)->kind != TOK_LPAREN) {
        return -1;
    }

    tbl = &db->tables[db->table_count];
    memset(tbl, 0, sizeof(*tbl));
    tbl->used = 1;
    copy_str(tbl->name, sizeof(tbl->name), name_tok->text);

    for (;;) {
        const Token *col_tok = ts_next(ts);
        const Token *type_tok = ts_next(ts);
        ColumnDef *cdef;

        if (col_tok->kind != TOK_IDENT || type_tok->kind != TOK_IDENT) {
            return -1;
        }
        if (tbl->col_count >= DB_MAX_COLS) {
            return -1;
        }
        cdef = &tbl->cols[tbl->col_count];
        copy_str(cdef->name, sizeof(cdef->name), col_tok->text);
        if (eq_ci(type_tok->text, "INT") || eq_ci(type_tok->text, "INTEGER")) {
            cdef->type = COL_INT;
        } else if (eq_ci(type_tok->text, "TEXT")) {
            cdef->type = COL_TEXT;
        } else {
            return -1;
        }
        tbl->col_count++;

        if (ts_peek(ts)->kind == TOK_COMMA) {
            ts_next(ts);
            continue;
        }
        if (ts_next(ts)->kind == TOK_RPAREN) {
            break;
        }
        return -1;
    }

    db->table_count++;
    res->ok = 1;
    return 0;
}

static int exec_insert(DbEngine *db, TokenStream *ts, QueryResult *res) {
    const Token *name_tok;
    Table *tbl;
    RowRecord row;
    int col;

    if (!ts_accept_kw(ts, "INTO")) {
        return -1;
    }
    name_tok = ts_next(ts);
    if (name_tok->kind != TOK_IDENT) {
        return -1;
    }
    tbl = db_find_table(db, name_tok->text);
    if (tbl == NULL || tbl->row_count >= DB_MAX_ROWS) {
        return -1;
    }
    if (!ts_accept_kw(ts, "VALUES") || ts_next(ts)->kind != TOK_LPAREN) {
        return -1;
    }

    memset(&row, 0, sizeof(row));
    row.alive = 1;
    for (col = 0; col < tbl->col_count; col++) {
        if (col > 0 && ts_next(ts)->kind != TOK_COMMA) {
            return -1;
        }
        if (parse_literal(ts, tbl->cols[col].type, &row.cells[col]) != 0) {
            return -1;
        }
    }
    if (ts_next(ts)->kind != TOK_RPAREN) {
        return -1;
    }

    tbl->rows[tbl->row_count++] = row;
    res->ok = 1;
    res->affected_rows = 1;
    return 0;
}

static int exec_update(DbEngine *db, TokenStream *ts, QueryResult *res) {
    const Token *name_tok;
    const Token *set_col_tok;
    const Token *eq_tok;
    Table *tbl;
    int set_col_idx;
    SqlValue new_val;
    int where_col;
    CmpOp where_op;
    SqlValue where_val;
    int i;
    int affected = 0;

    name_tok = ts_next(ts);
    if (name_tok->kind != TOK_IDENT) {
        return -1;
    }
    tbl = db_find_table(db, name_tok->text);
    if (tbl == NULL || !ts_accept_kw(ts, "SET")) {
        return -1;
    }
    set_col_tok = ts_next(ts);
    if (set_col_tok->kind != TOK_IDENT) {
        return -1;
    }
    set_col_idx = table_find_col(tbl, set_col_tok->text);
    if (set_col_idx < 0) {
        return -1;
    }
    eq_tok = ts_next(ts);
    if (eq_tok->kind != TOK_OP || strcmp(eq_tok->text, "=") != 0) {
        return -1;
    }
    if (parse_literal(ts, tbl->cols[set_col_idx].type, &new_val) != 0) {
        return -1;
    }
    if (parse_optional_where(ts, tbl, &where_col, &where_op, &where_val) != 0) {
        return -1;
    }

    for (i = 0; i < tbl->row_count; i++) {
        if (!tbl->rows[i].alive) {
            continue;
        }
        if (eval_where(&tbl->rows[i], where_col, where_op, &where_val)) {
            tbl->rows[i].cells[set_col_idx] = new_val;
            affected++;
        }
    }

    res->ok = 1;
    res->affected_rows = affected;
    return 0;
}

static int exec_delete(DbEngine *db, TokenStream *ts, QueryResult *res) {
    const Token *name_tok;
    Table *tbl;
    int where_col;
    CmpOp where_op;
    SqlValue where_val;
    int i;
    int affected = 0;

    if (!ts_accept_kw(ts, "FROM")) {
        return -1;
    }
    name_tok = ts_next(ts);
    if (name_tok->kind != TOK_IDENT) {
        return -1;
    }
    tbl = db_find_table(db, name_tok->text);
    if (tbl == NULL) {
        return -1;
    }
    if (parse_optional_where(ts, tbl, &where_col, &where_op, &where_val) != 0) {
        return -1;
    }

    for (i = 0; i < tbl->row_count; i++) {
        if (!tbl->rows[i].alive) {
            continue;
        }
        if (eval_where(&tbl->rows[i], where_col, where_op, &where_val)) {
            tbl->rows[i].alive = 0;
            affected++;
        }
    }

    res->ok = 1;
    res->affected_rows = affected;
    return 0;
}

static int exec_select(DbEngine *db, TokenStream *ts, QueryResult *res) {
    int select_all = 0;
    AggKind agg = AGG_NONE;
    char agg_col_name[DB_MAX_NAME_LEN];
    char proj_names[DB_MAX_COLS][DB_MAX_NAME_LEN];
    int proj_count = 0;
    int proj_indices[DB_MAX_COLS];
    const Token *tbl_tok;
    Table *tbl;
    int where_col;
    CmpOp where_op;
    SqlValue where_val;
    int order_col = -1;
    int order_desc = 0;
    int matched[DB_MAX_ROWS];
    int match_count = 0;
    int i;
    int j;

    agg_col_name[0] = '\0';

    if (ts_peek(ts)->kind == TOK_STAR) {
        ts_next(ts);
        select_all = 1;
    } else if (ts_peek(ts)->kind == TOK_IDENT && ts->pos + 1 < ts->count
               && ts->items[ts->pos + 1].kind == TOK_LPAREN) {
        const Token *fn_tok = ts_next(ts);
        const Token *arg_tok;
        ts_next(ts); /* '(' */
        arg_tok = ts_next(ts);
        if (ts_next(ts)->kind != TOK_RPAREN) {
            return -1;
        }
        if (eq_ci(fn_tok->text, "COUNT")) {
            agg = AGG_COUNT;
            if (arg_tok->kind == TOK_STAR) {
                copy_str(agg_col_name, sizeof(agg_col_name), "*");
            } else if (arg_tok->kind == TOK_IDENT) {
                copy_str(agg_col_name, sizeof(agg_col_name), arg_tok->text);
            } else {
                return -1;
            }
        } else if (eq_ci(fn_tok->text, "SUM")) {
            agg = AGG_SUM;
            if (arg_tok->kind != TOK_IDENT) return -1;
            copy_str(agg_col_name, sizeof(agg_col_name), arg_tok->text);
        } else if (eq_ci(fn_tok->text, "MIN")) {
            agg = AGG_MIN;
            if (arg_tok->kind != TOK_IDENT) return -1;
            copy_str(agg_col_name, sizeof(agg_col_name), arg_tok->text);
        } else if (eq_ci(fn_tok->text, "MAX")) {
            agg = AGG_MAX;
            if (arg_tok->kind != TOK_IDENT) return -1;
            copy_str(agg_col_name, sizeof(agg_col_name), arg_tok->text);
        } else {
            return -1;
        }
    } else {
        for (;;) {
            const Token *ctok = ts_next(ts);
            if (ctok->kind != TOK_IDENT || proj_count >= DB_MAX_COLS) {
                return -1;
            }
            copy_str(proj_names[proj_count], sizeof(proj_names[proj_count]), ctok->text);
            proj_count++;
            if (ts_peek(ts)->kind == TOK_COMMA) {
                ts_next(ts);
                continue;
            }
            break;
        }
    }

    if (!ts_accept_kw(ts, "FROM")) {
        return -1;
    }
    tbl_tok = ts_next(ts);
    if (tbl_tok->kind != TOK_IDENT) {
        return -1;
    }
    tbl = db_find_table(db, tbl_tok->text);
    if (tbl == NULL) {
        return -1;
    }

    if (parse_optional_where(ts, tbl, &where_col, &where_op, &where_val) != 0) {
        return -1;
    }

    if (ts_accept_kw(ts, "ORDER")) {
        const Token *ocol_tok;
        if (!ts_accept_kw(ts, "BY")) {
            return -1;
        }
        ocol_tok = ts_next(ts);
        if (ocol_tok->kind != TOK_IDENT) {
            return -1;
        }
        order_col = table_find_col(tbl, ocol_tok->text);
        if (order_col < 0) {
            return -1;
        }
        if (ts_accept_kw(ts, "DESC")) {
            order_desc = 1;
        } else {
            (void)ts_accept_kw(ts, "ASC");
        }
    }

    for (i = 0; i < tbl->row_count; i++) {
        if (!tbl->rows[i].alive) {
            continue;
        }
        if (eval_where(&tbl->rows[i], where_col, where_op, &where_val)) {
            matched[match_count++] = i;
        }
    }

    if (agg != AGG_NONE) {
        int64_t val = 0;
        if (agg == AGG_COUNT) {
            val = (int64_t)match_count;
        } else {
            int acol = table_find_col(tbl, agg_col_name);
            if (acol < 0 || tbl->cols[acol].type != COL_INT) {
                return -1;
            }
            if (match_count > 0 && (agg == AGG_MIN || agg == AGG_MAX)) {
                val = tbl->rows[matched[0]].cells[acol].int_val;
            }
            for (i = 0; i < match_count; i++) {
                int64_t cur = tbl->rows[matched[i]].cells[acol].int_val;
                if (agg == AGG_SUM) {
                    val += cur;
                } else if (agg == AGG_MIN && cur < val) {
                    val = cur;
                } else if (agg == AGG_MAX && cur > val) {
                    val = cur;
                }
            }
        }
        res->ok = 1;
        res->is_aggregate = 1;
        res->agg_value = val;
        res->row_count = 1;
        res->col_count = 1;
        res->rows[0][0].type = COL_INT;
        res->rows[0][0].int_val = val;
        return 0;
    }

    if (order_col >= 0 && match_count > 1) {
        /* Deterministic stable insertion sort on matched row indices. */
        for (i = 1; i < match_count; i++) {
            int key_idx = matched[i];
            j = i - 1;
            while (j >= 0) {
                int cmp = compare_values(
                    &tbl->rows[matched[j]].cells[order_col],
                    &tbl->rows[key_idx].cells[order_col]
                );
                int swap_needed = order_desc ? (cmp < 0) : (cmp > 0);
                if (!swap_needed) {
                    break;
                }
                matched[j + 1] = matched[j];
                j--;
            }
            matched[j + 1] = key_idx;
        }
    }

    if (select_all) {
        proj_count = tbl->col_count;
        for (i = 0; i < tbl->col_count; i++) {
            proj_indices[i] = i;
            copy_str(res->col_names[i], sizeof(res->col_names[i]), tbl->cols[i].name);
        }
    } else {
        for (i = 0; i < proj_count; i++) {
            int cidx = table_find_col(tbl, proj_names[i]);
            if (cidx < 0) {
                return -1;
            }
            proj_indices[i] = cidx;
            copy_str(res->col_names[i], sizeof(res->col_names[i]), tbl->cols[cidx].name);
        }
    }

    res->col_count = proj_count;
    res->row_count = match_count;
    for (i = 0; i < match_count; i++) {
        const RowRecord *src_row = &tbl->rows[matched[i]];
        for (j = 0; j < proj_count; j++) {
            res->rows[i][j] = src_row->cells[proj_indices[j]];
        }
    }
    res->ok = 1;
    return 0;
}

static int db_exec(DbEngine *db, const char *sql, QueryResult *res) {
    TokenStream ts;
    const Token *first;

    memset(res, 0, sizeof(*res));
    if (sql_tokenize(sql, &ts) != 0) {
        return -1;
    }
    first = ts_next(&ts);
    if (first->kind != TOK_IDENT) {
        return -1;
    }
    if (eq_ci(first->text, "CREATE")) {
        return exec_create_table(db, &ts, res);
    }
    if (eq_ci(first->text, "INSERT")) {
        return exec_insert(db, &ts, res);
    }
    if (eq_ci(first->text, "SELECT")) {
        return exec_select(db, &ts, res);
    }
    if (eq_ci(first->text, "UPDATE")) {
        return exec_update(db, &ts, res);
    }
    if (eq_ci(first->text, "DELETE")) {
        return exec_delete(db, &ts, res);
    }
    return -1;
}

/* ============================================================================
 * Persistent 4096-byte Binary Page File I/O
 *
 * Page 0 (Schema Catalog):
 *   [0..8)   Magic "WMDB0001"
 *   [8..12)  Page size (4096)
 *   [12..16) Total page count (1 + table_count)
 *   [16..20) Table count
 *   [20..24) FNV-1a checksum over [24..4096)
 *   [24..)   Packed table definitions (name, col_count, col defs)
 *
 * Pages 1..table_count (One 4096-byte data page per table):
 *   [0..4)   Page ID (1-based)
 *   [4..8)   Table index
 *   [8..12)  Live row count
 *   [12..16) FNV-1a checksum over [16..4096)
 *   [16..)   Packed live rows (each cell: 1B type + 8B int or 48B text)
 * ============================================================================ */

static int db_save_pages(const DbEngine *db, const char *path, uint32_t *out_pages) {
    uint8_t page[DB_PAGE_SIZE];
    FILE *fp;
    uint32_t total_pages = (uint32_t)(1 + db->table_count);
    size_t off;
    int t;
    int c;
    int r;

    fp = fopen(path, "wb");
    if (fp == NULL) {
        return -1;
    }

    /* Page 0: schema catalog */
    memset(page, 0, sizeof(page));
    memcpy(page, DB_PAGE_MAGIC, DB_MAGIC_LEN);
    put_u32_le(page + 8, DB_PAGE_SIZE);
    put_u32_le(page + 12, total_pages);
    put_u32_le(page + 16, (uint32_t)db->table_count);

    off = 24;
    for (t = 0; t < db->table_count; t++) {
        const Table *tbl = &db->tables[t];
        if (off + DB_MAX_NAME_LEN + 4 + (size_t)tbl->col_count * (DB_MAX_NAME_LEN + 1) > DB_PAGE_SIZE) {
            fclose(fp);
            return -1;
        }
        memcpy(page + off, tbl->name, DB_MAX_NAME_LEN);
        off += DB_MAX_NAME_LEN;
        put_u32_le(page + off, (uint32_t)tbl->col_count);
        off += 4;
        for (c = 0; c < tbl->col_count; c++) {
            memcpy(page + off, tbl->cols[c].name, DB_MAX_NAME_LEN);
            off += DB_MAX_NAME_LEN;
            page[off++] = (uint8_t)tbl->cols[c].type;
        }
    }
    put_u32_le(page + 20, fnv1a_32(page + 24, DB_PAGE_SIZE - 24));

    if (fwrite(page, 1, DB_PAGE_SIZE, fp) != DB_PAGE_SIZE) {
        fclose(fp);
        return -1;
    }

    /* Data pages 1..N */
    for (t = 0; t < db->table_count; t++) {
        const Table *tbl = &db->tables[t];
        uint32_t live_rows = 0;
        memset(page, 0, sizeof(page));
        off = 16;

        for (r = 0; r < tbl->row_count; r++) {
            if (!tbl->rows[r].alive) {
                continue;
            }
            for (c = 0; c < tbl->col_count; c++) {
                const SqlValue *val = &tbl->rows[r].cells[c];
                size_t need = (val->type == COL_INT) ? 9U : (1U + DB_MAX_TEXT_LEN);
                if (off + need > DB_PAGE_SIZE) {
                    fclose(fp);
                    return -1;
                }
                page[off++] = (uint8_t)val->type;
                if (val->type == COL_INT) {
                    put_i64_le(page + off, val->int_val);
                    off += 8;
                } else {
                    memcpy(page + off, val->text_val, DB_MAX_TEXT_LEN);
                    off += DB_MAX_TEXT_LEN;
                }
            }
            live_rows++;
        }

        put_u32_le(page + 0, (uint32_t)(t + 1));
        put_u32_le(page + 4, (uint32_t)t);
        put_u32_le(page + 8, live_rows);
        put_u32_le(page + 12, fnv1a_32(page + 16, DB_PAGE_SIZE - 16));

        if (fwrite(page, 1, DB_PAGE_SIZE, fp) != DB_PAGE_SIZE) {
            fclose(fp);
            return -1;
        }
    }

    if (fflush(fp) != 0 || fclose(fp) != 0) {
        return -1;
    }
    if (out_pages != NULL) {
        *out_pages = total_pages;
    }
    return 0;
}

static int db_load_pages(DbEngine *db, const char *path) {
    uint8_t page[DB_PAGE_SIZE];
    FILE *fp;
    uint32_t page_size;
    uint32_t total_pages;
    uint32_t table_count;
    uint32_t stored_crc;
    size_t off;
    uint32_t t;
    int c;
    uint32_t r;

    db_init(db);
    fp = fopen(path, "rb");
    if (fp == NULL) {
        return -1;
    }

    if (fread(page, 1, DB_PAGE_SIZE, fp) != DB_PAGE_SIZE) {
        fclose(fp);
        return -1;
    }
    if (memcmp(page, DB_PAGE_MAGIC, DB_MAGIC_LEN) != 0) {
        fclose(fp);
        return -1;
    }
    page_size = get_u32_le(page + 8);
    total_pages = get_u32_le(page + 12);
    table_count = get_u32_le(page + 16);
    stored_crc = get_u32_le(page + 20);

    if (page_size != DB_PAGE_SIZE || table_count > DB_MAX_TABLES || total_pages != 1U + table_count) {
        fclose(fp);
        return -1;
    }
    if (stored_crc != fnv1a_32(page + 24, DB_PAGE_SIZE - 24)) {
        fclose(fp);
        return -1;
    }

    off = 24;
    db->table_count = (int)table_count;
    for (t = 0; t < table_count; t++) {
        Table *tbl = &db->tables[t];
        uint32_t col_count;
        tbl->used = 1;
        memcpy(tbl->name, page + off, DB_MAX_NAME_LEN);
        tbl->name[DB_MAX_NAME_LEN - 1] = '\0';
        off += DB_MAX_NAME_LEN;
        col_count = get_u32_le(page + off);
        off += 4;
        if (col_count > DB_MAX_COLS) {
            fclose(fp);
            return -1;
        }
        tbl->col_count = (int)col_count;
        for (c = 0; c < tbl->col_count; c++) {
            memcpy(tbl->cols[c].name, page + off, DB_MAX_NAME_LEN);
            tbl->cols[c].name[DB_MAX_NAME_LEN - 1] = '\0';
            off += DB_MAX_NAME_LEN;
            tbl->cols[c].type = (ColType)page[off++];
        }
    }

    for (t = 0; t < table_count; t++) {
        Table *tbl = &db->tables[t];
        uint32_t page_id;
        uint32_t tbl_idx;
        uint32_t live_rows;
        uint32_t data_crc;

        if (fread(page, 1, DB_PAGE_SIZE, fp) != DB_PAGE_SIZE) {
            fclose(fp);
            return -1;
        }
        page_id = get_u32_le(page + 0);
        tbl_idx = get_u32_le(page + 4);
        live_rows = get_u32_le(page + 8);
        data_crc = get_u32_le(page + 12);

        if (page_id != t + 1U || tbl_idx != t || live_rows > DB_MAX_ROWS) {
            fclose(fp);
            return -1;
        }
        if (data_crc != fnv1a_32(page + 16, DB_PAGE_SIZE - 16)) {
            fclose(fp);
            return -1;
        }

        off = 16;
        tbl->row_count = (int)live_rows;
        for (r = 0; r < live_rows; r++) {
            RowRecord *row = &tbl->rows[r];
            row->alive = 1;
            for (c = 0; c < tbl->col_count; c++) {
                SqlValue *val = &row->cells[c];
                val->type = (ColType)page[off++];
                if (val->type == COL_INT) {
                    val->int_val = get_i64_le(page + off);
                    off += 8;
                } else {
                    memcpy(val->text_val, page + off, DB_MAX_TEXT_LEN);
                    val->text_val[DB_MAX_TEXT_LEN - 1] = '\0';
                    off += DB_MAX_TEXT_LEN;
                }
            }
        }
    }

    fclose(fp);
    return 0;
}

/* ============================================================================
 * End-to-End Verification Entry Point
 * ============================================================================ */

int main(void) {
    static DbEngine db;
    static DbEngine reloaded;
    static QueryResult res;
    const char *db_path = "/tmp/wmos_sql.db";
    uint32_t saved_pages = 0;
    int64_t total_rows = 0;
    int64_t total_sum = 0;

    db_init(&db);

    if (db_exec(&db, "CREATE TABLE orders (id INT, item TEXT, amount INT, status INT);", &res) != 0) {
        fprintf(stderr, "CREATE TABLE failed\n");
        return 1;
    }
    if (db_exec(&db, "INSERT INTO orders VALUES (1, 'kernel', 200, 1);", &res) != 0
        || db_exec(&db, "INSERT INTO orders VALUES (2, 'shell', 350, 1);", &res) != 0
        || db_exec(&db, "INSERT INTO orders VALUES (3, 'draft', 999, 0);", &res) != 0
        || db_exec(&db, "INSERT INTO orders VALUES (4, 'network', 150, 1);", &res) != 0
        || db_exec(&db, "INSERT INTO orders VALUES (5, 'graphics', 250, 1);", &res) != 0) {
        fprintf(stderr, "INSERT failed\n");
        return 2;
    }

    /* Update row 5 amount: 250 -> 350 */
    if (db_exec(&db, "UPDATE orders SET amount = 350 WHERE id = 5;", &res) != 0
        || res.affected_rows != 1) {
        fprintf(stderr, "UPDATE failed\n");
        return 3;
    }

    /* Delete draft row where status = 0 */
    if (db_exec(&db, "DELETE FROM orders WHERE status = 0;", &res) != 0
        || res.affected_rows != 1) {
        fprintf(stderr, "DELETE failed\n");
        return 4;
    }

    /* Persist to 4096-byte page file (fallback to cwd if /tmp unavailable on non-POSIX host). */
    if (db_save_pages(&db, db_path, &saved_pages) != 0) {
        db_path = "wmos_sql.db";
        if (db_save_pages(&db, db_path, &saved_pages) != 0) {
            fprintf(stderr, "page save failed\n");
            return 5;
        }
    }
    if (saved_pages != 2U) {
        fprintf(stderr, "unexpected saved page count=%u\n", (unsigned)saved_pages);
        remove(db_path);
        return 6;
    }

    /* Reload into completely clean DbEngine instance from binary pages on disk. */
    db_init(&db);
    if (db_load_pages(&reloaded, db_path) != 0) {
        fprintf(stderr, "page load/checksum verification failed\n");
        remove(db_path);
        return 7;
    }

    /* Ordered filtered query: SELECT ... WHERE ... ORDER BY DESC */
    if (db_exec(&reloaded, "SELECT id, item, amount FROM orders WHERE amount >= 150 ORDER BY amount DESC;", &res) != 0
        || res.row_count != 4
        || res.col_count != 3
        || res.rows[0][2].int_val != 350
        || res.rows[1][2].int_val != 350
        || res.rows[2][2].int_val != 200
        || res.rows[3][2].int_val != 150) {
        fprintf(stderr, "SELECT ORDER BY DESC failed\n");
        remove(db_path);
        return 8;
    }

    /* Exact TEXT equality predicate */
    if (db_exec(&reloaded, "SELECT id, item, amount FROM orders WHERE item = 'kernel';", &res) != 0
        || res.row_count != 1
        || res.rows[0][0].int_val != 1
        || strcmp(res.rows[0][1].text_val, "kernel") != 0
        || res.rows[0][2].int_val != 200) {
        fprintf(stderr, "SELECT TEXT WHERE failed\n");
        remove(db_path);
        return 9;
    }

    /* Aggregates: COUNT(*), SUM(amount), MIN(amount), MAX(amount) + filtered aggregates */
    if (db_exec(&reloaded, "SELECT COUNT(*) FROM orders;", &res) != 0 || !res.is_aggregate) {
        fprintf(stderr, "COUNT(*) failed\n");
        remove(db_path);
        return 10;
    }
    total_rows = res.agg_value;

    if (db_exec(&reloaded, "SELECT SUM(amount) FROM orders;", &res) != 0 || !res.is_aggregate) {
        fprintf(stderr, "SUM(amount) failed\n");
        remove(db_path);
        return 11;
    }
    total_sum = res.agg_value;

    if (total_rows != 4 || total_sum != 1050) {
        fprintf(stderr, "aggregate mismatch rows=%lld sum=%lld\n",
                (long long)total_rows, (long long)total_sum);
        remove(db_path);
        return 12;
    }

    if (db_exec(&reloaded, "SELECT COUNT(*) FROM orders WHERE amount > 200;", &res) != 0
        || res.agg_value != 2
        || db_exec(&reloaded, "SELECT SUM(amount) FROM orders WHERE id <= 2;", &res) != 0
        || res.agg_value != 550
        || db_exec(&reloaded, "SELECT MIN(amount) FROM orders;", &res) != 0
        || res.agg_value != 150
        || db_exec(&reloaded, "SELECT MAX(amount) FROM orders;", &res) != 0
        || res.agg_value != 350) {
        fprintf(stderr, "filtered/min/max aggregates failed\n");
        remove(db_path);
        return 13;
    }

    remove(db_path);
    printf("WMOS_SQL_PASS rows=%lld sum=%lld query=ok\n",
           (long long)total_rows, (long long)total_sum);
    return 0;
}
