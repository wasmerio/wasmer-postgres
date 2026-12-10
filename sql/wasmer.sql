-- Schema `wasmer` comes from the control file: CREATE EXTENSION creates it and runs this script
-- with it as the search_path. Names are still qualified, here and in the bodies below, because
-- the bodies run with the caller's search_path.
CREATE VIEW wasmer.instances AS
    SELECT id FROM wasmer._instances();
CREATE VIEW wasmer.exported_functions AS
    SELECT instance_id, name, inputs, outputs FROM wasmer._exported_functions();

-- Loads a module from its bytes and creates one function per export, `<namespace>.<export>`, in
-- the schema named `namespace`, which must exist. The extension never reads files: a caller that
-- has the module on the server uses `pg_read_binary_file`, which brings its own privilege check.
CREATE FUNCTION wasmer.new_instance(module bytea, namespace text) RETURNS text AS $$
DECLARE
    current_instance_id text;
    exported_function RECORD;
    exported_function_generated_inputs text;
    exported_function_parameters text;
    exported_function_returns text;
    exported_function_body text;
BEGIN
    -- Checked before loading, so that a wrong namespace costs no compilation and fails even for a
    -- module without exports. The name is compared as is: `MyNs` is the schema "MyNs".
    IF namespace IS NULL THEN
        RAISE EXCEPTION 'wasmer.new_instance: namespace must not be NULL'
            USING ERRCODE = 'null_value_not_allowed';
    END IF;
    IF NOT EXISTS (SELECT FROM pg_catalog.pg_namespace WHERE nspname = namespace) THEN
        RAISE EXCEPTION 'wasmer.new_instance: schema % does not exist', quote_ident(namespace)
            USING ERRCODE = 'invalid_schema_name',
                  HINT = format('Create it first: CREATE SCHEMA %I;', namespace);
    END IF;

    -- One row, possibly NULL: a failed wasmer._new_instance makes this function return NULL (0.1.0 parity).
    SELECT wasmer._new_instance(module) INTO STRICT current_instance_id;

    FOR exported_function IN
        SELECT
            name,
            inputs,
            CASE WHEN length(inputs) = 0 THEN 0
                 ELSE array_length(regexp_split_to_array(inputs, ','), 1) END AS input_arity,
            regexp_split_to_array(NULLIF(outputs, ''), ',') AS output_types,
            CASE WHEN length(outputs) = 0 THEN 0
                 ELSE array_length(regexp_split_to_array(outputs, ','), 1) END AS output_arity
        FROM wasmer.exported_functions
        WHERE instance_id = current_instance_id
    LOOP
        -- Postgres functions take at most 100 arguments (FUNC_MAX_ARGS) and the wrapper passes two
        -- more than it receives. Beyond that CREATE FUNCTION, or every later call, would fail.
        IF exported_function.input_arity > 98 THEN
            RAISE WARNING 'wasmer.new_instance: export `%` has more than 98 parameters, no function generated',
                exported_function.name;
            CONTINUE;
        END IF;
        -- Several results become OUT parameters, which count towards the same limit.
        IF exported_function.output_arity > 1
           AND exported_function.input_arity + exported_function.output_arity > 100 THEN
            RAISE WARNING 'wasmer.new_instance: export `%` has more than 100 parameters and results together, no function generated',
                exported_function.name;
            CONTINUE;
        END IF;

        -- An empty array can only reach a VARIADIC parameter with the explicit keyword.
        exported_function_generated_inputs :=
            CASE WHEN exported_function.input_arity = 0 THEN ', VARIADIC ARRAY[]::int8[]' ELSE '' END;
        FOR nth IN 1..exported_function.input_arity LOOP
            exported_function_generated_inputs :=
                exported_function_generated_inputs || format(', CAST($%s AS int8)', nth);
        END LOOP;

        -- The export name is arbitrary text from the module. It and the body it appears in are
        -- passed as quoted literals (%L), never spliced between dollar quotes: a name containing
        -- the dollar-quote tag would end the body and run the rest of the name as SQL.
        exported_function_parameters := exported_function.inputs; -- built from a fixed list of type names
        IF exported_function.output_arity = 0 THEN
            exported_function_returns := 'void';
            exported_function_body := format(
                E'BEGIN\n' ||
                E'    PERFORM wasmer._invoke_function_noret(%1$L, %2$L%3$s);\n' ||
                E'END;',
                current_instance_id,                 -- 1
                exported_function.name,              -- 2
                exported_function_generated_inputs   -- 3
            );
        ELSIF exported_function.output_arity = 1 THEN
            exported_function_returns := exported_function.output_types[1]; -- likewise
            exported_function_body := format(
                E'DECLARE\n' ||
                E'    output %1$s;\n' ||
                E'BEGIN\n' ||
                E'    SELECT wasmer._invoke_function_oneret(%2$L, %3$L%4$s) INTO STRICT output;\n' ||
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
                E'    outputs int8[];\n' ||
                E'BEGIN\n' ||
                E'    SELECT wasmer._invoke_function_multiret(%1$L, %2$L%3$s) INTO STRICT outputs;\n',
                current_instance_id,                 -- 1
                exported_function.name,              -- 2
                exported_function_generated_inputs   -- 3
            );
            FOR nth IN 1..exported_function.output_arity LOOP
                exported_function_parameters := concat_ws(', ',
                    NULLIF(exported_function_parameters, ''),
                    format('OUT r%s %s', nth - 1, exported_function.output_types[nth]));
                exported_function_body := exported_function_body ||
                    format(E'    r%s := outputs[%s];\n', nth - 1, nth);
            END LOOP;
            exported_function_body := exported_function_body || 'END;';
        END IF;

        EXECUTE format(
            'CREATE OR REPLACE FUNCTION %1$I.%2$I(%3$s) RETURNS %4$s LANGUAGE plpgsql AS %5$L',
            namespace,                           -- 1
            exported_function.name,              -- 2
            exported_function_parameters,        -- 3: type names and OUT r<n>, nothing from the module
            exported_function_returns,           -- 4: likewise
            exported_function_body               -- 5
        );
    END LOOP;

    RETURN current_instance_id;
END;
$$ LANGUAGE plpgsql;
