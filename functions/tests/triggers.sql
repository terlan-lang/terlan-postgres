-- A scalar export and the trigger entry points share this module.
SELECT changes.reorder(3, 9);
INSERT INTO stock(code, quantity, locked) VALUES ('A', 3, true), ('B', 12, false);
UPDATE stock SET quantity = CASE code WHEN 'A' THEN 8 ELSE 7 END;
DO $$
BEGIN
    BEGIN
        UPDATE stock SET quantity = -1;
        RAISE EXCEPTION 'expected a rejected negative quantity';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO stock VALUES ('C', NULL);
        RAISE EXCEPTION 'expected explicit null input rejection';
    EXCEPTION WHEN null_value_not_allowed THEN NULL;
    END;
    BEGIN
        CREATE TRIGGER bad_type BEFORE UPDATE ON stock
        FOR EACH ROW EXECUTE FUNCTION changes.valid('check', 'new.code');
        UPDATE stock SET quantity = 0;
        RAISE EXCEPTION 'expected a type mismatch';
    EXCEPTION WHEN datatype_mismatch THEN NULL;
    END;
    BEGIN
        CREATE TRIGGER bad_column BEFORE UPDATE ON stock
        FOR EACH ROW EXECUTE FUNCTION changes.valid('check', 'new.missing');
        UPDATE stock SET quantity = 0;
        RAISE EXCEPTION 'expected an unknown column';
    EXCEPTION WHEN undefined_column THEN NULL;
    END;
END $$;
SELECT code, quantity, delta FROM stock ORDER BY code;
DELETE FROM stock RETURNING code;
SELECT code FROM stock;
