-- Schema `wasmer` comes from the control file: CREATE EXTENSION creates it and runs this script
-- with it as the search_path. Names are still qualified, here and in the bodies below, because
-- the bodies run with the caller's search_path.
CREATE VIEW wasmer.instances AS
    SELECT id FROM wasmer._instances();
CREATE VIEW wasmer.exported_functions AS
    SELECT instance_id, name, inputs, outputs FROM wasmer._exported_functions();
-- Every module loaded with wasmer.new_instance, so that any backend can load it on the first call
-- to one of its functions (src/modules.rs). It grants nothing: only the extension reads and
-- writes it, as its owner, so that the bytes behind an id never change. Users see wasmer.modules.
-- pg_dump includes its rows, so the generated functions keep working after a restore.
CREATE TABLE wasmer._modules (
    id uuid PRIMARY KEY,     -- derived from a hash of `module`, checked again on every load
    module bytea NOT NULL    -- the wasm bytes, never compiled code
);
SELECT pg_catalog.pg_extension_config_dump('wasmer._modules', '');
CREATE VIEW wasmer.modules AS
    SELECT id, pg_catalog.octet_length(module) AS size FROM wasmer._modules;

-- A view grants nothing to PUBLIC by default, unlike a function. USAGE on schema wasmer is what
-- decides who may use the extension; without these, wasmer.new_instance (which reads
-- wasmer.exported_functions) works for superusers only.
GRANT SELECT ON wasmer.instances, wasmer.exported_functions, wasmer.modules TO PUBLIC;

-- Loads a module from its bytes and creates one function per export, `<namespace>.<export>`, in
-- the schema named `namespace`, which must exist. The extension never reads files: a caller that
-- has the module on the server uses `pg_read_binary_file`, which brings its own privilege check.
--
-- Its own search_path is fixed (SET below), so that nothing in the caller's, such as a schema
-- before pg_catalog, can replace a built-in it calls. The bodies it generates are compiled with
-- the caller's search_path, so every name they contain is qualified, types included.
CREATE FUNCTION wasmer.new_instance(module bytea, namespace text) RETURNS uuid AS $$
DECLARE
    current_instance_id uuid;
    exported_function RECORD;
    exported_function_generated_inputs text;
    exported_function_parameters text;
    exported_function_returns text;
    exported_function_body text;
BEGIN
    -- Checked before loading, so that a wrong namespace costs no compilation and fails even for a
    -- module without exports. The name is compared as is: `MyNs` is the schema "MyNs".
    IF module IS NULL THEN
        RAISE EXCEPTION 'wasmer.new_instance: module must not be NULL'
            USING ERRCODE = 'null_value_not_allowed';
    END IF;
    IF namespace IS NULL THEN
        RAISE EXCEPTION 'wasmer.new_instance: namespace must not be NULL'
            USING ERRCODE = 'null_value_not_allowed';
    END IF;
    IF NOT EXISTS (SELECT FROM pg_catalog.pg_namespace WHERE nspname = namespace) THEN
        RAISE EXCEPTION 'wasmer.new_instance: schema % does not exist', quote_ident(namespace)
            USING ERRCODE = 'invalid_schema_name',
                  HINT = format('Create it first: CREATE SCHEMA %I;', namespace);
    END IF;

    -- Raises an ERROR when the module cannot be compiled or instantiated. Registers it in
    -- wasmer._modules for the other backends.
    current_instance_id := wasmer._new_instance(module);

    FOR exported_function IN
        SELECT
            name,
            inputs,
            cardinality(inputs) AS input_arity,
            outputs,
            cardinality(outputs) AS output_arity
        FROM wasmer.exported_functions
        WHERE instance_id = current_instance_id
    LOOP
        -- A NULL type: f32, f64, v128 or a reference, which cannot be passed yet. A function would
        -- only ever raise an ERROR.
        IF array_position(exported_function.inputs || exported_function.outputs, NULL) IS NOT NULL THEN
            RAISE WARNING 'wasmer.new_instance: export `%` takes or returns a type that has no SQL counterpart, no function generated',
                exported_function.name
                USING HINT = 'Only i32 and i64 parameters and results are supported.';
            CONTINUE;
        END IF;

        -- Postgres would cut a longer name to max_identifier_length bytes, with only a NOTICE, and
        -- two exports that share that prefix would become one function. An empty name is no
        -- identifier at all: CREATE FUNCTION would fail, and with it every other export.
        IF octet_length(exported_function.name) NOT BETWEEN 1 AND current_setting('max_identifier_length')::int THEN
            RAISE WARNING 'wasmer.new_instance: export `%` has a name that cannot be a function name, no function generated',
                exported_function.name
                USING HINT = format('A name must be 1 to %s bytes long.', current_setting('max_identifier_length'));
            CONTINUE;
        END IF;

        -- Postgres functions take at most 100 parameters (FUNC_MAX_ARGS), OUT parameters included:
        -- one per result when there are several. Beyond that CREATE FUNCTION would fail.
        -- The parentheses matter: PL/pgSQL ends an IF condition at the first THEN outside them.
        IF exported_function.input_arity
           + (CASE WHEN exported_function.output_arity > 1 THEN exported_function.output_arity ELSE 0 END)
           > 100 THEN
            RAISE WARNING 'wasmer.new_instance: export `%` needs more than 100 parameters, no function generated',
                exported_function.name;
            CONTINUE;
        END IF;

        -- The arguments reach the export as one array:
        -- `ARRAY[CAST($1 AS pg_catalog.int8), …]::pg_catalog.int8[]`.
        exported_function_generated_inputs := format('ARRAY[%s]::pg_catalog.int8[]', (
            SELECT string_agg(format('CAST($%s AS pg_catalog.int8)', nth), ', ' ORDER BY nth)
            FROM generate_series(1, exported_function.input_arity) AS nth
        ));

        -- The export name is arbitrary text from the module. It and the body it appears in are
        -- passed as quoted literals (%L), never spliced between dollar quotes: a name containing
        -- the dollar-quote tag would end the body and run the rest of the name as SQL.
        -- Type names come from a fixed list (int4, int8), nothing from the module.
        exported_function_parameters := coalesce((
            SELECT string_agg('pg_catalog.' || type, ', ' ORDER BY nth)
            FROM unnest(exported_function.inputs) WITH ORDINALITY AS input(type, nth)
        ), '');
        IF exported_function.output_arity = 0 THEN
            exported_function_returns := 'void';
            exported_function_body := format(
                E'BEGIN\n' ||
                E'    PERFORM wasmer._invoke_function_noret(%1$L::pg_catalog.uuid, %2$L, %3$s);\n' ||
                E'END;',
                current_instance_id,                 -- 1
                exported_function.name,              -- 2
                exported_function_generated_inputs   -- 3
            );
        ELSIF exported_function.output_arity = 1 THEN
            exported_function_returns := 'pg_catalog.' || exported_function.outputs[1];
            exported_function_body := format(
                E'DECLARE\n' ||
                E'    output %1$s;\n' ||
                E'BEGIN\n' ||
                E'    SELECT wasmer._invoke_function_oneret(%2$L::pg_catalog.uuid, %3$L, %4$s) INTO STRICT output;\n' ||
                E'    RETURN output;\n' ||
                E'END;',
                exported_function_returns,           -- 1
                current_instance_id,                 -- 2
                exported_function.name,              -- 3
                exported_function_generated_inputs   -- 4
            );
        ELSE
            -- `RETURNS int4,int8` is not SQL: the results become OUT parameters r0, r1, …, and the
            -- function returns a record.
            exported_function_returns := 'record';
            exported_function_body := format(
                E'DECLARE\n' ||
                E'    outputs pg_catalog.int8[];\n' ||
                E'BEGIN\n' ||
                E'    SELECT wasmer._invoke_function_multiret(%1$L::pg_catalog.uuid, %2$L, %3$s) INTO STRICT outputs;\n',
                current_instance_id,                 -- 1
                exported_function.name,              -- 2
                exported_function_generated_inputs   -- 3
            );
            FOR nth IN 1..exported_function.output_arity LOOP
                exported_function_parameters := concat_ws(', ',
                    NULLIF(exported_function_parameters, ''),
                    format('OUT r%s pg_catalog.%s', nth - 1, exported_function.outputs[nth]));
                exported_function_body := exported_function_body ||
                    format(E'    r%s := outputs[%s];\n', nth - 1, nth);
            END LOOP;
            exported_function_body := exported_function_body || 'END;';
        END IF;

        EXECUTE format(
            -- STRICT: a NULL argument cannot be passed to wasm, so the result is NULL and the
            -- export is not called. Without it, the internal functions would do the same.
            -- SET wasmer.module tags the function with its module, for wasmer.remove_module.
            'CREATE OR REPLACE FUNCTION %1$I.%2$I(%3$s) RETURNS %4$s LANGUAGE plpgsql STRICT '
                'SET wasmer.module = %6$L AS %5$L',
            namespace,                           -- 1
            exported_function.name,              -- 2
            exported_function_parameters,        -- 3: type names and OUT r<n>, nothing from the module
            exported_function_returns,           -- 4: likewise
            exported_function_body,              -- 5
            current_instance_id::text            -- 6: as wasmer.remove_module matches it
        );
    END LOOP;

    RETURN current_instance_id;
END;
$$ LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp;

-- Drops the functions wasmer.new_instance generated for module `id`, in every schema, then
-- unregisters it and unloads it from this connection. Returns whether it was registered. Other
-- connections keep their instance until they end.
--
-- The functions are dropped with the caller's rights: one the caller may not drop raises an ERROR,
-- and then nothing is removed. A module that several roles loaded into their own schemas is
-- removed once its other users have dropped their functions, or by a superuser.
--
-- A generated function is recognised by its tag, `SET wasmer.module = '<id>'`: whatever else is
-- in the schema stays, as does a function that has since been replaced by one of another module
-- (CREATE OR REPLACE), which carries that module's tag. Only functions are: a procedure tagged by
-- hand, which DROP FUNCTION refuses, would keep anyone from removing the module.
CREATE FUNCTION wasmer.remove_module(id uuid) RETURNS boolean AS $$
DECLARE
    generated regprocedure;
BEGIN
    IF remove_module.id IS NULL THEN
        RAISE EXCEPTION 'wasmer.remove_module: id must not be NULL'
            USING ERRCODE = 'null_value_not_allowed';
    END IF;

    FOR generated IN
        SELECT p.oid::regprocedure
        FROM pg_proc AS p
        WHERE p.prokind = 'f'
          AND format('wasmer.module=%s', remove_module.id) = ANY (p.proconfig)
        ORDER BY p.oid
    LOOP
        -- regprocedure prints schema-qualified, quoted names under this search_path.
        EXECUTE format('DROP FUNCTION %s', generated);
    END LOOP;

    RETURN wasmer._remove_module(remove_module.id);
END;
$$ LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp;
