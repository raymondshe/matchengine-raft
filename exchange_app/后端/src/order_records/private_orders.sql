-- Older resting orders remain visible even after newer orders leave the book.
-- Start both reads at the owner's indexes before looking up details and OCO links.
WITH recent AS (
 SELECT seq FROM orders WHERE uid=?1 ORDER BY seq DESC LIMIT 150
), visible AS MATERIALIZED (
 SELECT seq FROM orders WHERE uid=?1 AND state='open'
 UNION SELECT seq FROM recent
)
SELECT o.*,g.plan AS grid_id,g.cell AS grid_cell,z.batch AS scaled_id,z.level AS scaled_level FROM visible v CROSS JOIN account_order_details o
LEFT JOIN spot_grid_legs g ON g.child=o.id LEFT JOIN scaled_legs z ON z.child=o.id
WHERE o.seq=v.seq AND o.uid=?1 ORDER BY o.seq DESC
