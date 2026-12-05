CREATE SCHEMA wasmer;
CREATE VIEW wasmer.instances AS
    SELECT id, wasm_file FROM wasmer__instances();
CREATE VIEW wasmer.exported_functions AS
    SELECT instance_id, name, inputs, outputs FROM wasmer__exported_functions();

CREATE FUNCTION wasmer_new_instance(module_pathname text, namespace text) RETURNS text AS $$
DECLARE
    current_instance_id text;
    exported_function RECORD;
    exported_function_generated_inputs text;
    exported_function_generated_outputs text;
    exported_function_body text;
BEGIN
    -- One row, possibly NULL: a failed wasmer__new_instance makes this function return NULL (0.1.0 parity).
    SELECT wasmer__new_instance(module_pathname) INTO STRICT current_instance_id;

    FOR exported_function IN
        SELECT
            name,
            inputs,
            CASE WHEN length(inputs) = 0 THEN 0
                 ELSE array_length(regexp_split_to_array(inputs, ','), 1) END AS input_arity,
            outputs
        FROM wasmer.exported_functions
        WHERE instance_id = current_instance_id
    LOOP
        -- wasmer 7 loads multi-value modules; `RETURNS int4,int8` would be a syntax error that
        -- aborts the whole load, so such exports get no wrapper.
        IF position(',' IN exported_function.outputs) > 0 THEN
            RAISE WARNING 'wasmer_new_instance: export `%` returns more than one value, no function generated',
                exported_function.name;
            CONTINUE;
        END IF;

        -- Postgres functions take at most 100 arguments (FUNC_MAX_ARGS) and the wrapper passes two
        -- more than it receives. Beyond that CREATE FUNCTION, or every later call, would fail.
        IF exported_function.input_arity > 98 THEN
            RAISE WARNING 'wasmer_new_instance: export `%` has more than 98 parameters, no function generated',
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

        IF length(exported_function.outputs) > 0 THEN
            exported_function_generated_outputs := exported_function.outputs;
        ELSE
            exported_function_generated_outputs := 'integer';
        END IF;

        -- The export name is arbitrary text from the module. It and the body it appears in are
        -- passed as quoted literals (%L), never spliced between dollar quotes: a name containing
        -- the dollar-quote tag would end the body and run the rest of the name as SQL.
        exported_function_body := format(
            E'DECLARE\n' ||
            E'    output %1$s;\n' ||
            E'BEGIN\n' ||
            E'    SELECT wasmer__invoke_function(%2$L, %3$L%4$s) INTO STRICT output;\n' ||
            E'    RETURN output;\n' ||
            E'END;',
            exported_function_generated_outputs, -- 1
            current_instance_id,                 -- 2
            exported_function.name,              -- 3
            exported_function_generated_inputs   -- 4
        );
        EXECUTE format(
            'CREATE OR REPLACE FUNCTION %1$I(%2$s) RETURNS %3$s LANGUAGE plpgsql AS %4$L',
            namespace || '_' || exported_function.name, -- 1: a single identifier, quoted as a whole
            exported_function.inputs,                   -- 2: built from a fixed list of type names
            exported_function_generated_outputs,        -- 3: likewise
            exported_function_body                      -- 4
        );
    END LOOP;

    RETURN current_instance_id;
END;
$$ LANGUAGE plpgsql;
