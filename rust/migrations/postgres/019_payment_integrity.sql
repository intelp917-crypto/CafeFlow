-- Payment integrity repairs.
--
-- 1. A concurrent checkout could create two open bills for one order, so every
--    report that sums `bills` counted the money twice. Keep the newest open bill
--    and void the rest (history is preserved, nothing is deleted).
-- 2. Enforce one open bill per order from now on.
-- 3. Negative balances are impossible by design; repair any row a race left
--    behind before the application started locking the order row.

UPDATE bills SET status = 'void'
WHERE status = 'open'
  AND id <> (
    SELECT kept.id FROM bills kept
    WHERE kept.order_id = bills.order_id AND kept.status = 'open'
    ORDER BY kept.created_at DESC, kept.id DESC
    LIMIT 1
  );

CREATE UNIQUE INDEX IF NOT EXISTS ux_bills_open_order
  ON bills (order_id) WHERE status = 'open';

UPDATE orders SET paid_total = GREATEST(paid_total, 0) WHERE paid_total < 0;
UPDATE bills SET paid_total = GREATEST(paid_total, 0) WHERE paid_total < 0;
