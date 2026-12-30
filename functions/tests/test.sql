CREATE TEMP TABLE products (project text, code text, quantity bigint);
INSERT INTO products VALUES ('west','A',3), ('west','B',12), ('east','C',1);
PREPARE report(bigint,bigint,text) AS
SELECT code, inventory.reorder(quantity, $1) AS units,
       inventory.label(code, quantity, $2) AS label
FROM products WHERE project = $3 ORDER BY code;
EXECUTE report(9,9,'west');
EXECUTE report(2,2,'west');
SELECT inventory.reorder(NULL,9) IS NULL;
SELECT checks.label('λ''1', 9, 12);
SELECT encode(checks.echo(decode('00ff7f', 'hex')), 'hex'), checks.enabled(), checks.rate(-1.25, true);
SELECT checks.divide(11, 2);
