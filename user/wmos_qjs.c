/*
 * WMOS Ring-3 QuickJS ES2023 Runner (linked statically with musl + official bellard/quickjs).
 * Runs natively on Linux x86_64 and inside WMOS hardware-isolated Ring-3 with SSE2 IEEE-754 FP.
 */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "quickjs.h"

/*
 * Baseline x86-64-v1 128-bit integer division/modulo helpers.
 * Overrides host amd64v3 libgcc.a (_udivmodti4.o) so dist/qjs.elf contains zero BMI/LZCNT instructions.
 */
typedef unsigned __int128 wmos_u128;
typedef __int128 wmos_i128;

wmos_u128 __udivmodti4(wmos_u128 n, wmos_u128 d, wmos_u128 *rem) {
    if (d == 0) {
        if (rem) *rem = 0;
        return 0;
    }
    if (n < d) {
        if (rem) *rem = n;
        return 0;
    }
    if (d == 1) {
        if (rem) *rem = 0;
        return n;
    }
    if ((unsigned long long)(n >> 64) == 0 && (unsigned long long)(d >> 64) == 0) {
        unsigned long long n64 = (unsigned long long)n;
        unsigned long long d64 = (unsigned long long)d;
        if (rem) *rem = (wmos_u128)(n64 % d64);
        return (wmos_u128)(n64 / d64);
    }
    wmos_u128 q = 0;
    wmos_u128 r = 0;
    unsigned long long hi = (unsigned long long)(n >> 64);
    unsigned long long lo = (unsigned long long)n;
    int msb = hi ? (127 - __builtin_clzll(hi)) : (lo ? (63 - __builtin_clzll(lo)) : 0);
    for (int i = msb; i >= 0; i--) {
        r = (r << 1) | ((n >> i) & 1u);
        if (r >= d) {
            r -= d;
            q |= ((wmos_u128)1 << i);
        }
    }
    if (rem) *rem = r;
    return q;
}

wmos_u128 __udivti3(wmos_u128 a, wmos_u128 b) {
    return __udivmodti4(a, b, NULL);
}

wmos_u128 __umodti3(wmos_u128 a, wmos_u128 b) {
    wmos_u128 r = 0;
    (void)__udivmodti4(a, b, &r);
    return r;
}

wmos_i128 __divti3(wmos_i128 a, wmos_i128 b) {
    int neg = 0;
    wmos_u128 ua = (wmos_u128)a;
    wmos_u128 ub = (wmos_u128)b;
    if (a < 0) {
        ua = (wmos_u128)0 - ua;
        neg ^= 1;
    }
    if (b < 0) {
        ub = (wmos_u128)0 - ub;
        neg ^= 1;
    }
    wmos_u128 uq = __udivmodti4(ua, ub, NULL);
    return neg ? (wmos_i128)((wmos_u128)0 - uq) : (wmos_i128)uq;
}

wmos_i128 __modti3(wmos_i128 a, wmos_i128 b) {
    int neg = 0;
    wmos_u128 ua = (wmos_u128)a;
    wmos_u128 ub = (wmos_u128)b;
    if (a < 0) {
        ua = (wmos_u128)0 - ua;
        neg = 1;
    }
    if (b < 0) {
        ub = (wmos_u128)0 - ub;
    }
    wmos_u128 ur = 0;
    (void)__udivmodti4(ua, ub, &ur);
    return neg ? (wmos_i128)((wmos_u128)0 - ur) : (wmos_i128)ur;
}

#define WMOS_QJS_MEM_LIMIT   (16u * 1024u * 1024u)
#define WMOS_QJS_STACK_LIMIT (192u * 1024u)
#define WMOS_QJS_MAX_TICKS   5000u

static unsigned int g_interrupt_ticks = 0;

static int wmos_interrupt_handler(JSRuntime *rt, void *opaque) {
    (void)rt;
    (void)opaque;
    g_interrupt_ticks++;
    return g_interrupt_ticks > WMOS_QJS_MAX_TICKS;
}

static JSValue js_print(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    for (int i = 0; i < argc; i++) {
        if (i != 0) {
            fputc(' ', stdout);
        }
        const char *str = JS_ToCString(ctx, argv[i]);
        if (!str) {
            return JS_EXCEPTION;
        }
        fputs(str, stdout);
        JS_FreeCString(ctx, str);
    }
    fputc('\n', stdout);
    fflush(stdout);
    return JS_UNDEFINED;
}

static void register_globals(JSContext *ctx, int dom_mode) {
    JSValue global_obj = JS_GetGlobalObject(ctx);

    JS_SetPropertyStr(ctx, global_obj, "print", JS_NewCFunction(ctx, js_print, "print", 1));

    JSValue console_obj = JS_NewObject(ctx);
    JS_SetPropertyStr(ctx, console_obj, "log", JS_NewCFunction(ctx, js_print, "log", 1));
    JS_SetPropertyStr(ctx, console_obj, "info", JS_NewCFunction(ctx, js_print, "info", 1));
    JS_SetPropertyStr(ctx, console_obj, "warn", JS_NewCFunction(ctx, js_print, "warn", 1));
    JS_SetPropertyStr(ctx, console_obj, "error", JS_NewCFunction(ctx, js_print, "error", 1));
    JS_SetPropertyStr(ctx, global_obj, "console", console_obj);

    JSValue wmos_obj = JS_NewObject(ctx);
    JS_SetPropertyStr(ctx, wmos_obj, "os", JS_NewString(ctx, "WMOS v22.0.0"));
    JS_SetPropertyStr(ctx, wmos_obj, "engine", JS_NewString(ctx, "QuickJS ES2023 (Ring-3 ELF64)"));
    JS_SetPropertyStr(ctx, wmos_obj, "arch", JS_NewString(ctx, "x86_64-sse2"));
    JS_SetPropertyStr(ctx, global_obj, "WMOS", wmos_obj);

    JS_FreeValue(ctx, global_obj);

    if (dom_mode) {
        static const char dom_prelude[] =
            "var window = globalThis;\n"
            "var navigator = { userAgent: 'WMOS-Chrome/22.0 (QuickJS ES2023 Ring-3; Zero-Trust Ed25519; TLS 1.3)' };\n"
            "var document = {\n"
            "  title: '',\n"
            "  write: function() { print(Array.prototype.slice.call(arguments).join('')); },\n"
            "  writeln: function() { print(Array.prototype.slice.call(arguments).join('')); },\n"
            "  getElementById: function(id) {\n"
            "    return {\n"
            "      id: id,\n"
            "      set innerText(v) { print('#' + id + ': ' + String(v)); },\n"
            "      set textContent(v) { print('#' + id + ': ' + String(v)); },\n"
            "      set innerHTML(v) { print('#' + id + ': ' + String(v)); }\n"
            "    };\n"
            "  }\n"
            "};\n";
        JSValue r = JS_Eval(ctx, dom_prelude, sizeof(dom_prelude) - 1, "<dom-prelude>", JS_EVAL_TYPE_GLOBAL);
        JS_FreeValue(ctx, r);
    }
}

static void dump_exception(JSContext *ctx) {
    JSValue exc = JS_GetException(ctx);
    const char *msg = JS_ToCString(ctx, exc);
    if (msg) {
        fprintf(stdout, "JS Error: %s\n", msg);
        JS_FreeCString(ctx, msg);
    } else {
        fprintf(stdout, "JS Error: [exception]\n");
    }
    if (JS_IsError(ctx, exc)) {
        JSValue stack = JS_GetPropertyStr(ctx, exc, "stack");
        if (!JS_IsUndefined(stack)) {
            const char *st = JS_ToCString(ctx, stack);
            if (st && st[0] != '\0') {
                fprintf(stdout, "%s", st);
                if (st[strlen(st) - 1] != '\n') {
                    fputc('\n', stdout);
                }
            }
            if (st) {
                JS_FreeCString(ctx, st);
            }
        }
        JS_FreeValue(ctx, stack);
    }
    JS_FreeValue(ctx, exc);
    fflush(stdout);
}

static char *read_stream_all(FILE *fp, size_t *out_len) {
    size_t cap = 4096;
    size_t len = 0;
    char *buf = (char *)malloc(cap);
    if (!buf) {
        return NULL;
    }
    for (;;) {
        if (len + 2048 >= cap) {
            if (cap >= 512u * 1024u) {
                break;
            }
            cap *= 2;
            char *nb = (char *)realloc(buf, cap);
            if (!nb) {
                free(buf);
                return NULL;
            }
            buf = nb;
        }
        size_t n = fread(buf + len, 1, 2048, fp);
        len += n;
        if (n < 2048) {
            break;
        }
    }
    buf[len] = '\0';
    *out_len = len;
    return buf;
}

static int run_source(const char *code, size_t len, const char *filename, int print_result, int dom_mode) {
    JSRuntime *rt = JS_NewRuntime();
    if (!rt) {
        fprintf(stdout, "qjs: failed to create JSRuntime\n");
        return 1;
    }
    JS_SetMemoryLimit(rt, WMOS_QJS_MEM_LIMIT);
    JS_SetMaxStackSize(rt, WMOS_QJS_STACK_LIMIT);
    JS_SetInterruptHandler(rt, wmos_interrupt_handler, NULL);

    JSContext *ctx = JS_NewContext(rt);
    if (!ctx) {
        JS_FreeRuntime(rt);
        fprintf(stdout, "qjs: failed to create JSContext\n");
        return 1;
    }

    register_globals(ctx, dom_mode);

    int rc = 0;
    JSValue val = JS_Eval(ctx, code, len, filename, JS_EVAL_TYPE_GLOBAL);
    if (JS_IsException(val)) {
        dump_exception(ctx);
        rc = 1;
    } else {
        if (print_result && !JS_IsUndefined(val)) {
            const char *res = JS_ToCString(ctx, val);
            if (res) {
                fputs(res, stdout);
                fputc('\n', stdout);
                JS_FreeCString(ctx, res);
            }
        }
        JS_FreeValue(ctx, val);

        JSContext *job_ctx = NULL;
        int jobs = 0;
        while (jobs < 256) {
            int err = JS_ExecutePendingJob(rt, &job_ctx);
            if (err <= 0) {
                if (err < 0 && job_ctx) {
                    dump_exception(job_ctx);
                    rc = 1;
                }
                break;
            }
            jobs++;
        }
    }

    fflush(stdout);
    JS_FreeContext(ctx);
    JS_FreeRuntime(rt);
    return rc;
}

int main(int argc, char **argv) {
    if (argc >= 2 && (strcmp(argv[1], "--version") == 0 || strcmp(argv[1], "-v") == 0)) {
        printf("QuickJS ES2023 (%s | Ring-3 ELF64 musl SSE2 on WMOS)\n", CONFIG_VERSION);
        return 0;
    }

    if (argc >= 3 && (strcmp(argv[1], "-e") == 0 || strcmp(argv[1], "--eval") == 0)) {
        return run_source(argv[2], strlen(argv[2]), "<eval>", 1, 0);
    }

    if (argc >= 2 && strcmp(argv[1], "--dom") == 0) {
        size_t len = 0;
        char *buf = read_stream_all(stdin, &len);
        if (!buf) {
            return 1;
        }
        int rc = run_source(buf, len, "<script>", 0, 1);
        free(buf);
        return rc;
    }

    if (argc < 2 || strcmp(argv[1], "-") == 0) {
        size_t len = 0;
        char *buf = read_stream_all(stdin, &len);
        if (!buf) {
            return 1;
        }
        int rc = run_source(buf, len, "<stdin>", 1, 0);
        free(buf);
        return rc;
    }

    FILE *fp = fopen(argv[1], "rb");
    if (!fp) {
        fprintf(stdout, "qjs: cannot open '%s'\n", argv[1]);
        return 1;
    }
    size_t len = 0;
    char *buf = read_stream_all(fp, &len);
    fclose(fp);
    if (!buf) {
        return 1;
    }
    int rc = run_source(buf, len, argv[1], 0, 0);
    free(buf);
    return rc;
}
