-- The n-th Fibonacci number modulo 1 000 000 007, as benchmarks/fibonacci.rs computes it.
CREATE OR REPLACE FUNCTION fibonacci(n integer) RETURNS bigint AS $$
DECLARE
    counter bigint := 1;
    i bigint := 0;
    j bigint := 1;
    k bigint;
BEGIN
    IF (n < 1) THEN
        RETURN 0;
    END IF;

    WHILE counter <= n LOOP
        counter := counter + 1;
        k := (i + j) % 1000000007;
        i := j;
        j := k;
    END LOOP;

    RETURN i;
END;
$$ LANGUAGE plpgsql;
