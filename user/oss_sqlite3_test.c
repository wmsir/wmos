/*
 * WMOS Real Upstream SQLite3 Ring-3 Certification Harness (user/oss_sqlite3_test.c)
 *
 * Pure ISO C99 program (zero floating-point operations) designed to link
 * directly against the official upstream SQLite3 amalgamation (sqlite3.c /
 * sqlite3.h) compiled with:
 *   -DSQLITE_THREADSAFE=0
 *   -DSQLITE_OMIT_LOAD_EXTENSION
 *   -DSQLITE_OMIT_SHARED_CACHE
 * and baseline x86-64-v1 `musl-gcc -static -no-pie`.
 *
 * Exercises both an in-memory (`:memory:`) database and a persistent temp-file
 * database (`/tmp/wmos_sqlite3_cert.db`, falling back to `:memory:` if `/tmp`
 * is read-only or unavailable):
 *   1. DDL with PRIMARY KEY, UNIQUE index, CHECK, and FOREIGN KEY enforcement
 *   2. Explicit BEGIN TRANSACTION -> multi-row INSERT -> SAVEPOINT ->
 *      ROLLBACK TO SAVEPOINT -> RELEASE -> COMMIT + full ROLLBACK check
 *   3. Parameterized prepared statement (sqlite3_prepare_v2 / sqlite3_bind_* /
 *      sqlite3_step) running INNER JOIN + GROUP BY + SUM/COUNT + ORDER BY
 *   4. CREATE TRIGGER audit_log verification across committed & rolled-back rows
 *   5. Temp DB cleanup and canonical pass marker output:
 *      SQLITE3_OSS_PASS version=<sqlite3_libversion()> rows=3 total=900 acid=ok trigger=ok
 */

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "sqlite3.h"

#define CERT_TEMP_DB_PATH "/tmp/wmos_sqlite3_cert.db"
#define CERT_EXPECTED_ROWS 3
#define CERT_EXPECTED_TOTAL 900L

static int exec_sql(sqlite3 *db, const char *db_label, const char *step, const char *sql) {
    char *errmsg = NULL;
    int rc = sqlite3_exec(db, sql, NULL, NULL, &errmsg);
    if (rc != SQLITE_OK) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=%s rc=%d err=%s\n",
                db_label,
                step,
                rc,
                errmsg != NULL ? errmsg : sqlite3_errmsg(db));
        if (errmsg != NULL) {
            sqlite3_free(errmsg);
        }
        return -1;
    }
    return 0;
}

static int expect_constraint_fail(
    sqlite3 *db,
    const char *db_label,
    const char *step,
    const char *sql
) {
    char *errmsg = NULL;
    int rc = sqlite3_exec(db, sql, NULL, NULL, &errmsg);
    if (errmsg != NULL) {
        sqlite3_free(errmsg);
    }
    if (rc != SQLITE_CONSTRAINT) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=%s expected=SQLITE_CONSTRAINT got=%d\n",
                db_label,
                step,
                rc);
        return -1;
    }
    return 0;
}

static int query_i64_pair(
    sqlite3 *db,
    const char *db_label,
    const char *step,
    const char *sql,
    int64_t *out_first,
    int64_t *out_second
) {
    sqlite3_stmt *stmt = NULL;
    int rc = sqlite3_prepare_v2(db, sql, -1, &stmt, NULL);
    if (rc != SQLITE_OK || stmt == NULL) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=%s prepare_rc=%d err=%s\n",
                db_label,
                step,
                rc,
                sqlite3_errmsg(db));
        return -1;
    }

    rc = sqlite3_step(stmt);
    if (rc != SQLITE_ROW) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=%s step_rc=%d err=%s\n",
                db_label,
                step,
                rc,
                sqlite3_errmsg(db));
        sqlite3_finalize(stmt);
        return -1;
    }

    *out_first = (int64_t)sqlite3_column_int64(stmt, 0);
    if (out_second != NULL) {
        *out_second = (int64_t)sqlite3_column_int64(stmt, 1);
    }

    sqlite3_finalize(stmt);
    return 0;
}

static void cleanup_temp_db(const char *base_path) {
    char aux_path[256];
    static const char *const suffixes[] = { "", "-journal", "-wal", "-shm" };
    size_t i;

    for (i = 0; i < sizeof(suffixes) / sizeof(suffixes[0]); i++) {
        size_t base_len = strlen(base_path);
        size_t suf_len = strlen(suffixes[i]);
        if (base_len + suf_len + 1U <= sizeof(aux_path)) {
            memcpy(aux_path, base_path, base_len);
            memcpy(aux_path + base_len, suffixes[i], suf_len + 1U);
            (void)remove(aux_path);
        }
    }
}

static int open_temp_or_fallback(const char *path, sqlite3 **out_db, int *used_file) {
    sqlite3 *db = NULL;
    int rc;
    char *errmsg = NULL;

    *out_db = NULL;
    *used_file = 0;
    cleanup_temp_db(path);

    rc = sqlite3_open_v2(path, &db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, NULL);
    if (rc == SQLITE_OK && db != NULL) {
        rc = sqlite3_exec(
            db,
            "CREATE TABLE IF NOT EXISTS _wmos_probe(id INTEGER PRIMARY KEY);"
            "DROP TABLE _wmos_probe;",
            NULL,
            NULL,
            &errmsg
        );
        if (errmsg != NULL) {
            sqlite3_free(errmsg);
            errmsg = NULL;
        }
        if (rc == SQLITE_OK) {
            *out_db = db;
            *used_file = 1;
            return 0;
        }
    }

    if (db != NULL) {
        sqlite3_close(db);
        db = NULL;
    }
    cleanup_temp_db(path);

    rc = sqlite3_open_v2(":memory:", &db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, NULL);
    if (rc != SQLITE_OK || db == NULL) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=fallback_memory step=open rc=%d err=%s\n",
                rc,
                db != NULL ? sqlite3_errmsg(db) : "oom");
        if (db != NULL) {
            sqlite3_close(db);
        }
        return -1;
    }

    *out_db = db;
    *used_file = 0;
    return 0;
}

static int run_certification_suite(
    sqlite3 *db,
    const char *db_label,
    int *out_rows,
    int64_t *out_total
) {
    int64_t fk_enabled = 0;
    int64_t cnt = 0;
    int64_t sum = 0;
    sqlite3_stmt *stmt = NULL;
    int rc;
    int row_idx = 0;
    int64_t total = 0;

    static const char *const expected_slugs[CERT_EXPECTED_ROWS] = {
        "compute",
        "storage",
        "network"
    };
    static const int64_t expected_counts[CERT_EXPECTED_ROWS] = { 2, 1, 1 };
    static const int64_t expected_sums[CERT_EXPECTED_ROWS] = { 450, 300, 150 };

    if (exec_sql(db, db_label, "pragma_fk", "PRAGMA foreign_keys = ON;") != 0) {
        return -1;
    }
    if (query_i64_pair(db, db_label, "verify_fk_pragma", "PRAGMA foreign_keys;", &fk_enabled, NULL) != 0) {
        return -1;
    }
    if (fk_enabled != 1) {
        fprintf(stderr, "SQLITE3_OSS_FAIL db=%s step=verify_fk_pragma val=%ld\n", db_label, (long)fk_enabled);
        return -1;
    }

    if (exec_sql(
            db,
            db_label,
            "create_schema",
            "CREATE TABLE categories ("
            "  id INTEGER PRIMARY KEY,"
            "  slug TEXT NOT NULL UNIQUE,"
            "  label TEXT NOT NULL"
            ");"
            "CREATE TABLE orders ("
            "  id INTEGER PRIMARY KEY,"
            "  category_id INTEGER NOT NULL,"
            "  sku TEXT NOT NULL,"
            "  amount INTEGER NOT NULL CHECK(amount > 0),"
            "  FOREIGN KEY(category_id) REFERENCES categories(id) ON DELETE RESTRICT"
            ");"
            "CREATE UNIQUE INDEX idx_orders_sku ON orders(sku);"
            "CREATE TABLE audit_log ("
            "  id INTEGER PRIMARY KEY AUTOINCREMENT,"
            "  event_type TEXT NOT NULL,"
            "  order_sku TEXT NOT NULL,"
            "  amount INTEGER NOT NULL"
            ");"
        ) != 0) {
        return -1;
    }

    if (exec_sql(
            db,
            db_label,
            "create_trigger",
            "CREATE TRIGGER trg_orders_after_insert "
            "AFTER INSERT ON orders "
            "BEGIN "
            "  INSERT INTO audit_log(event_type, order_sku, amount) "
            "  VALUES ('INSERT', NEW.sku, NEW.amount); "
            "END;"
        ) != 0) {
        return -1;
    }

    if (exec_sql(
            db,
            db_label,
            "seed_categories",
            "INSERT INTO categories(id, slug, label) VALUES "
            "  (1, 'compute', 'Compute Nodes'),"
            "  (2, 'storage', 'NVMe Arrays'),"
            "  (3, 'network', 'NIC Fabrics');"
        ) != 0) {
        return -1;
    }

    if (expect_constraint_fail(
            db,
            db_label,
            "fk_violation",
            "INSERT INTO orders(id, category_id, sku, amount) VALUES (99, 999, 'SKU-BAD-FK', 100);"
        ) != 0) {
        return -1;
    }

    if (expect_constraint_fail(
            db,
            db_label,
            "unique_violation",
            "INSERT INTO categories(id, slug, label) VALUES (4, 'compute', 'Duplicate');"
        ) != 0) {
        return -1;
    }

    if (exec_sql(db, db_label, "begin_tx", "BEGIN TRANSACTION;") != 0) {
        return -1;
    }

    if (exec_sql(
            db,
            db_label,
            "insert_orders",
            "INSERT INTO orders(id, category_id, sku, amount) VALUES "
            "  (101, 1, 'SKU-CPU-01', 200),"
            "  (102, 1, 'SKU-GPU-01', 250),"
            "  (103, 2, 'SKU-NVME-01', 300),"
            "  (104, 3, 'SKU-NIC-01', 150);"
        ) != 0) {
        (void)exec_sql(db, db_label, "abort_tx", "ROLLBACK;");
        return -1;
    }

    if (exec_sql(db, db_label, "savepoint", "SAVEPOINT sp_tentative;") != 0) {
        (void)exec_sql(db, db_label, "abort_tx", "ROLLBACK;");
        return -1;
    }

    if (exec_sql(
            db,
            db_label,
            "insert_tentative",
            "INSERT INTO orders(id, category_id, sku, amount) VALUES "
            "  (901, 1, 'SKU-TMP-01', 5000),"
            "  (902, 2, 'SKU-TMP-02', 7000);"
        ) != 0) {
        (void)exec_sql(db, db_label, "abort_tx", "ROLLBACK;");
        return -1;
    }

    if (query_i64_pair(
            db,
            db_label,
            "verify_pre_rollback",
            "SELECT COUNT(*), COALESCE(SUM(amount), 0) FROM orders;",
            &cnt,
            &sum
        ) != 0) {
        (void)exec_sql(db, db_label, "abort_tx", "ROLLBACK;");
        return -1;
    }
    if (cnt != 6 || sum != 12900) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=verify_pre_rollback cnt=%ld sum=%ld\n",
                db_label,
                (long)cnt,
                (long)sum);
        (void)exec_sql(db, db_label, "abort_tx", "ROLLBACK;");
        return -1;
    }

    if (exec_sql(db, db_label, "rollback_savepoint", "ROLLBACK TO SAVEPOINT sp_tentative;") != 0) {
        (void)exec_sql(db, db_label, "abort_tx", "ROLLBACK;");
        return -1;
    }

    if (exec_sql(db, db_label, "release_savepoint", "RELEASE SAVEPOINT sp_tentative;") != 0) {
        (void)exec_sql(db, db_label, "abort_tx", "ROLLBACK;");
        return -1;
    }

    if (exec_sql(db, db_label, "commit_tx", "COMMIT;") != 0) {
        (void)exec_sql(db, db_label, "abort_tx", "ROLLBACK;");
        return -1;
    }

    if (exec_sql(
            db,
            db_label,
            "full_tx_rollback",
            "BEGIN TRANSACTION;"
            "INSERT INTO orders(id, category_id, sku, amount) VALUES (903, 3, 'SKU-TMP-03', 8000);"
            "ROLLBACK;"
        ) != 0) {
        return -1;
    }

    if (query_i64_pair(
            db,
            db_label,
            "verify_post_commit",
            "SELECT COUNT(*), COALESCE(SUM(amount), 0) FROM orders;",
            &cnt,
            &sum
        ) != 0) {
        return -1;
    }
    if (cnt != 4 || sum != CERT_EXPECTED_TOTAL) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=verify_post_commit cnt=%ld sum=%ld\n",
                db_label,
                (long)cnt,
                (long)sum);
        return -1;
    }

    if (expect_constraint_fail(
            db,
            db_label,
            "unique_index_violation",
            "INSERT INTO orders(id, category_id, sku, amount) VALUES (105, 1, 'SKU-CPU-01', 100);"
        ) != 0) {
        return -1;
    }

    rc = sqlite3_prepare_v2(
        db,
        "SELECT c.slug, COUNT(o.id) AS item_count, SUM(o.amount) AS cat_total "
        "FROM categories c "
        "INNER JOIN orders o ON o.category_id = c.id "
        "WHERE o.amount >= ?1 AND c.slug != ?2 "
        "GROUP BY c.id, c.slug "
        "ORDER BY cat_total DESC, c.slug ASC;",
        -1,
        &stmt,
        NULL
    );
    if (rc != SQLITE_OK || stmt == NULL) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=prepare_join rc=%d err=%s\n",
                db_label,
                rc,
                sqlite3_errmsg(db));
        return -1;
    }

    if (sqlite3_bind_int64(stmt, 1, 100) != SQLITE_OK ||
        sqlite3_bind_text(stmt, 2, "excluded", -1, SQLITE_STATIC) != SQLITE_OK) {
        fprintf(stderr, "SQLITE3_OSS_FAIL db=%s step=bind err=%s\n", db_label, sqlite3_errmsg(db));
        sqlite3_finalize(stmt);
        return -1;
    }

    while ((rc = sqlite3_step(stmt)) == SQLITE_ROW) {
        const unsigned char *slug_u = sqlite3_column_text(stmt, 0);
        const char *slug = (const char *)slug_u;
        int64_t row_cnt = (int64_t)sqlite3_column_int64(stmt, 1);
        int64_t row_sum = (int64_t)sqlite3_column_int64(stmt, 2);

        if (row_idx >= CERT_EXPECTED_ROWS || slug == NULL ||
            strcmp(slug, expected_slugs[row_idx]) != 0 ||
            row_cnt != expected_counts[row_idx] ||
            row_sum != expected_sums[row_idx]) {
            fprintf(stderr,
                    "SQLITE3_OSS_FAIL db=%s step=join_row idx=%d slug=%s cnt=%ld sum=%ld\n",
                    db_label,
                    row_idx,
                    slug != NULL ? slug : "(null)",
                    (long)row_cnt,
                    (long)row_sum);
            sqlite3_finalize(stmt);
            return -1;
        }
        total += row_sum;
        row_idx += 1;
    }

    if (rc != SQLITE_DONE) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=join_done rc=%d err=%s\n",
                db_label,
                rc,
                sqlite3_errmsg(db));
        sqlite3_finalize(stmt);
        return -1;
    }
    sqlite3_finalize(stmt);

    if (row_idx != CERT_EXPECTED_ROWS || total != CERT_EXPECTED_TOTAL) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=join_totals rows=%d total=%ld\n",
                db_label,
                row_idx,
                (long)total);
        return -1;
    }

    if (query_i64_pair(
            db,
            db_label,
            "verify_trigger_audit",
            "SELECT COUNT(*), COALESCE(SUM(amount), 0) FROM audit_log WHERE event_type = 'INSERT';",
            &cnt,
            &sum
        ) != 0) {
        return -1;
    }
    if (cnt != 4 || sum != CERT_EXPECTED_TOTAL) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=verify_trigger_audit cnt=%ld sum=%ld\n",
                db_label,
                (long)cnt,
                (long)sum);
        return -1;
    }

    if (query_i64_pair(
            db,
            db_label,
            "verify_trigger_no_tmp",
            "SELECT COUNT(*) FROM audit_log WHERE order_sku LIKE 'SKU-TMP-%';",
            &cnt,
            NULL
        ) != 0) {
        return -1;
    }
    if (cnt != 0) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=%s step=verify_trigger_no_tmp tmp_rows=%ld\n",
                db_label,
                (long)cnt);
        return -1;
    }

    *out_rows = row_idx;
    *out_total = total;
    return 0;
}

int main(void) {
    sqlite3 *mem_db = NULL;
    sqlite3 *file_db = NULL;
    int mem_rows = 0;
    int64_t mem_total = 0;
    int file_rows = 0;
    int64_t file_total = 0;
    int used_file = 0;
    int rc;

    rc = sqlite3_open_v2(":memory:", &mem_db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, NULL);
    if (rc != SQLITE_OK || mem_db == NULL) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL db=memory step=open rc=%d err=%s\n",
                rc,
                mem_db != NULL ? sqlite3_errmsg(mem_db) : "oom");
        if (mem_db != NULL) {
            sqlite3_close(mem_db);
        }
        return 1;
    }

    if (run_certification_suite(mem_db, "memory", &mem_rows, &mem_total) != 0) {
        sqlite3_close(mem_db);
        return 1;
    }
    sqlite3_close(mem_db);

    if (open_temp_or_fallback(CERT_TEMP_DB_PATH, &file_db, &used_file) != 0) {
        return 1;
    }

    if (run_certification_suite(
            file_db,
            used_file ? "temp_file" : "fallback_memory",
            &file_rows,
            &file_total
        ) != 0) {
        sqlite3_close(file_db);
        if (used_file) {
            cleanup_temp_db(CERT_TEMP_DB_PATH);
        }
        return 1;
    }
    sqlite3_close(file_db);

    if (used_file) {
        cleanup_temp_db(CERT_TEMP_DB_PATH);
    }

    if (mem_rows != CERT_EXPECTED_ROWS || mem_total != CERT_EXPECTED_TOTAL ||
        file_rows != CERT_EXPECTED_ROWS || file_total != CERT_EXPECTED_TOTAL) {
        fprintf(stderr,
                "SQLITE3_OSS_FAIL step=final_mismatch mem=(%d,%ld) file=(%d,%ld)\n",
                mem_rows,
                (long)mem_total,
                file_rows,
                (long)file_total);
        return 1;
    }

    printf("SQLITE3_OSS_PASS version=%s rows=%d total=%ld acid=ok trigger=ok\n",
           sqlite3_libversion(),
           file_rows,
           (long)file_total);
    return 0;
}
