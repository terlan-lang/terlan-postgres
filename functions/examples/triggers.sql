CREATE TABLE stock (
    code text PRIMARY KEY, quantity bigint NOT NULL, delta bigint,
    locked boolean NOT NULL DEFAULT false
);

CREATE TRIGGER check_stock BEFORE INSERT OR UPDATE ON stock
FOR EACH ROW EXECUTE FUNCTION changes.valid('check', 'new.quantity');

CREATE TRIGGER track_delta BEFORE UPDATE ON stock
FOR EACH ROW EXECUTE FUNCTION changes.change('set.delta', 'old.quantity', 'new.quantity');

CREATE TRIGGER protect_stock BEFORE DELETE ON stock
FOR EACH ROW EXECUTE FUNCTION changes.removable('filter', 'old.locked');

CREATE TRIGGER publish_stock AFTER UPDATE ON stock
FOR EACH ROW WHEN (OLD.quantity IS DISTINCT FROM NEW.quantity)
EXECUTE FUNCTION changes.changed('notify.inventory_changed', 'new.code', 'old.quantity', 'new.quantity');
