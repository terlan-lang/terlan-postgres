/* Included only by bridge.c. Resolve against the live tuple descriptor so
 * schema changes cannot leave cached offsets or stale type assumptions. */
static int column_number(TupleDesc desc, const char *name, terlan_kind_t kind) {
    for (int i = 0; i < desc->natts; ++i) {
        Form_pg_attribute attr = TupleDescAttr(desc, i);
        if (attr->attisdropped || strcmp(NameStr(attr->attname), name)) continue;
        if (attr->atttypid != sql_type(kind))
            ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH),
                            errmsg("Unexpected type for Terlan trigger column \"%s\"", name)));
        return i + 1;
    }
    ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN),
                    errmsg("Unknown Terlan trigger column \"%s\"", name)));
    return 0;
}

static inline Datum fire_trigger(FunctionCallInfo fcinfo, const char *name) {
    CHECK_FOR_INTERRUPTS();
    if (!CALLED_AS_TRIGGER(fcinfo)) elog(ERROR, "Expected a Terlan trigger invocation");
    TriggerData *data = (TriggerData *)fcinfo->context;
    TriggerEvent event = data->tg_event;
    Trigger *trigger = data->tg_trigger;
    if (!TRIGGER_FIRED_FOR_ROW(event) || TRIGGER_FIRED_INSTEAD(event))
        elog(ERROR, "Terlan requires a BEFORE or AFTER row trigger");

    const terlan_export_t *fn = resolve(fcinfo, name, true);
    int arity = (int)terlan_export_arity(fn);
    if (trigger->tgnargs != arity + 1 || arity > FUNC_MAX_ARGS)
        elog(ERROR, "Trigger %s expects an action and %d column arguments", name, arity);
    TupleDesc desc = RelationGetDescr(data->tg_relation);
    HeapTuple old = TRIGGER_FIRED_BY_INSERT(event) ? NULL : data->tg_trigtuple;
    HeapTuple next = TRIGGER_FIRED_BY_UPDATE(event) ? data->tg_newtuple :
                     TRIGGER_FIRED_BY_INSERT(event) ? data->tg_trigtuple : NULL;
    terlan_arg_t args[FUNC_MAX_ARGS];
    for (int i = 0; i < arity; ++i) {
        const char *spec = trigger->tgargs[i + 1];
        HeapTuple row = !strncmp(spec, "old.", 4) ? old :
                        !strncmp(spec, "new.", 4) ? next : NULL;
        if (!row) elog(ERROR, "Invalid or unavailable Terlan trigger input: %s", spec);
        terlan_kind_t kind = terlan_export_parameter(fn, i);
        int column = column_number(desc, spec + 4, kind);
        if (row == next && TRIGGER_FIRED_BEFORE(event) && TupleDescAttr(desc, column - 1)->attgenerated)
            elog(ERROR, "Generated column is unavailable before the write: %s", spec);
        bool missing;
        Datum value = heap_getattr(row, column, desc, &missing);
        if (missing)
            ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED),
                            errmsg("NULL Terlan trigger input: %s", spec)));
        args[i] = argument(kind, value);
    }

    const char *action = trigger->tgargs[0];
    terlan_kind_t result = terlan_export_return(fn);
    if (!strcmp(action, "check") || !strcmp(action, "filter")) {
        bool filter = !strcmp(action, "filter");
        if (result != TERLAN_BOOL || !TRIGGER_FIRED_BEFORE(event))
            elog(ERROR, "Terlan check and filter require a BEFORE trigger returning Bool");
        if (!DatumGetBool(call_export(fn, args))) {
            if (filter) PG_RETURN_POINTER(NULL);
            ereport(ERROR, (errcode(ERRCODE_CHECK_VIOLATION),
                            errmsg("Terlan trigger %s rejected the row", name)));
        }
    } else if (!strncmp(action, "set.", 4)) {
        if (!next || !TRIGGER_FIRED_BEFORE(event))
            elog(ERROR, "Terlan set requires BEFORE INSERT or UPDATE");
        int column = column_number(desc, action + 4, result);
        if (TupleDescAttr(desc, column - 1)->attgenerated)
            elog(ERROR, "Cannot set a generated column");
        Datum value = call_export(fn, args);
        bool missing = false;
        next = heap_modify_tuple_by_cols(next, desc, 1, &column, &value, &missing);
    } else if (!strncmp(action, "notify.", 7)) {
        if (result != TERLAN_STRING || !TRIGGER_FIRED_AFTER(event) || !action[7])
            elog(ERROR, "Terlan notify requires an AFTER trigger returning String and a channel");
        Async_Notify(action + 7, TextDatumGetCString(call_export(fn, args)));
    } else {
        elog(ERROR, "Unknown Terlan trigger action: %s", action);
    }
    PG_RETURN_POINTER(next ? next : old);
}

#define TERLAN_TRIGGER(symbol, name, arity)                                      \
    StaticAssertDecl(arity <= FUNC_MAX_ARGS, "Too many trigger inputs for " name); \
    PG_FUNCTION_INFO_V1(symbol);                                                  \
    Datum symbol(PG_FUNCTION_ARGS) { return fire_trigger(fcinfo, name); }
