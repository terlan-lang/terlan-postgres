/* Compiled with a private export list and the matching TLIB image. */
#include "postgres.h"
#include "fmgr.h"
#include "access/htup_details.h"
#include "catalog/pg_type_d.h"
#include "commands/async.h"
#include "commands/trigger.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "terlan.h"

PG_MODULE_MAGIC;

extern const unsigned char terlan_pg_image[], terlan_pg_end[];

typedef struct {
    MemoryContextCallback cleanup;
    terlan_library_t *library;
    const terlan_export_t *function;
} Binding;

static void release_library(void *ptr) {
    Binding *binding = ptr;
    terlan_library_destroy(binding->library);
}

static void check_result(terlan_result_t *r) {
    char message[512];
    if (terlan_result_status(r) == TERLAN_OK) return;
    const char *reason = r ? terlan_result_text(r) : "allocation failed";
    int n = pg_mbcliplen(reason, strlen(reason), sizeof message - 1);
    memcpy(message, reason, n);
    message[n] = 0;
    terlan_result_free(r);
    ereport(ERROR, (errmsg("Terlan function failed"), errdetail_internal("%s", message)));
}

static Oid sql_type(terlan_kind_t kind) {
    switch (kind) {
        case TERLAN_INT: return INT8OID;
        case TERLAN_FLOAT: return FLOAT8OID;
        case TERLAN_BOOL: return BOOLOID;
        case TERLAN_STRING: return TEXTOID;
        case TERLAN_BYTES: return BYTEAOID;
        default: elog(ERROR, "Unsupported Terlan type");
    }
    return InvalidOid;
}

static const terlan_export_t *resolve(FunctionCallInfo fcinfo, const char *name, bool trigger) {
    FmgrInfo *info = fcinfo->flinfo;
    Binding *binding = info->fn_extra;
    if (binding) return binding->function;
    if (GetDatabaseEncoding() != PG_UTF8) elog(ERROR, "Terlan requires a UTF-8 database");

    /* Release the worker when PostgreSQL releases this expression, including
     * aborts. Never hold a PostgreSQL argument pointer in this context. */
    binding = MemoryContextAllocZero(info->fn_mcxt, sizeof *binding);
    binding->cleanup.func = release_library;
    binding->cleanup.arg = binding;
    MemoryContextRegisterResetCallback(info->fn_mcxt, &binding->cleanup);

    terlan_vm_t *vm = terlan_vm_create(TERLAN_WORKER, TERLAN_STD);
    if (!vm) elog(ERROR, "Cannot configure Terlan evaluator");
    size_t size = (uintptr_t)terlan_pg_end - (uintptr_t)terlan_pg_image;
    terlan_result_t *loaded = terlan_load_library(vm, terlan_pg_image, size, &binding->library);
    terlan_vm_destroy(vm);
    check_result(loaded);
    terlan_result_free(loaded);

    int nargs;
    Oid *types;
    Oid result = get_func_signature(info->fn_oid, &types, &nargs);
    const terlan_export_t *fn = terlan_library_find(binding->library, name);
    if (!fn || get_func_retset(info->fn_oid) || nargs != PG_NARGS()
        || (trigger ? (nargs != 0 || result != TRIGGEROID)
                    : (terlan_export_arity(fn) != (size_t)nargs || sql_type(terlan_export_return(fn)) != result)))
        elog(ERROR, "Unexpected PostgreSQL signature for %s", name);
    for (int i = 0; i < nargs; ++i)
        if (sql_type(terlan_export_parameter(fn, i)) != types[i])
            elog(ERROR, "Unexpected PostgreSQL argument %d for %s", i + 1, name);
    binding->function = fn;
    info->fn_extra = binding;
    return fn;
}

static Datum convert(terlan_result_t *r, terlan_kind_t kind) {
    int64_t integer;
    int32_t boolean;
    double floating;
    size_t n = terlan_result_length(r);
    const void *data = terlan_result_data(r);
    if (terlan_result_kind(r) != kind) elog(ERROR, "Unexpected Terlan result type");
    switch (kind) {
        case TERLAN_INT:
            if (terlan_result_int(r, &integer)) return Int64GetDatum(integer);
            break;
        case TERLAN_BOOL:
            if (terlan_result_bool(r, &boolean)) return BoolGetDatum(boolean);
            break;
        case TERLAN_FLOAT:
            if (terlan_result_float(r, &floating)) return Float8GetDatum(floating);
            break;
        case TERLAN_STRING:
            pg_verify_mbstr(PG_UTF8, data, n, false);
            return PointerGetDatum(cstring_to_text_with_len(data, n));
        case TERLAN_BYTES: {
            bytea *bytes = palloc(VARHDRSZ + n);
            SET_VARSIZE(bytes, VARHDRSZ + n);
            memcpy(VARDATA(bytes), data, n);
            return PointerGetDatum(bytes);
        }
    }
    elog(ERROR, "Invalid Terlan return value");
    return (Datum)0;
}

static terlan_arg_t argument(terlan_kind_t kind, Datum value) {
    terlan_arg_t arg = { .kind = kind };
    switch (kind) {
        case TERLAN_INT: arg.value.integer = DatumGetInt64(value); break;
        case TERLAN_FLOAT: arg.value.floating = DatumGetFloat8(value); break;
        case TERLAN_BOOL: arg.value.boolean = DatumGetBool(value); break;
        case TERLAN_STRING:
        case TERLAN_BYTES: {
            struct varlena *v = PG_DETOAST_DATUM_PACKED(value);
            arg.value.buffer.data = VARDATA_ANY(v);
            arg.value.buffer.length = VARSIZE_ANY_EXHDR(v);
            break;
        }
        default: elog(ERROR, "Unsupported Terlan argument");
    }
    return arg;
}

static Datum call_export(const terlan_export_t *fn, const terlan_arg_t *args) {
    terlan_result_t *r = terlan_export_call(fn, args, terlan_export_arity(fn));
    check_result(r);
    Datum result = (Datum)0;
    PG_TRY();
    {
        result = convert(r, terlan_export_return(fn));
    }
    PG_FINALLY();
    {
        terlan_result_free(r);
    }
    PG_END_TRY();
    CHECK_FOR_INTERRUPTS();
    return result;
}

static inline Datum invoke(FunctionCallInfo fcinfo, const char *name) {
    CHECK_FOR_INTERRUPTS();
    const terlan_export_t *fn = resolve(fcinfo, name, false);
    terlan_arg_t args[FUNC_MAX_ARGS];
    for (int i = 0; i < PG_NARGS(); ++i) {
        if (PG_ARGISNULL(i)) PG_RETURN_NULL();
        args[i] = argument(terlan_export_parameter(fn, i), PG_GETARG_DATUM(i));
    }
    return call_export(fn, args);
}

#include "trigger.h"

#define TERLAN_FUNCTION(symbol, name, arity)                                       \
    StaticAssertDecl(arity <= FUNC_MAX_ARGS, "Too many SQL arguments for " name);  \
    PG_FUNCTION_INFO_V1(symbol);                                                   \
    Datum symbol(PG_FUNCTION_ARGS) { return invoke(fcinfo, name); }
#include "exports.inc"
