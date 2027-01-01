-- One component per distinct amount in wallets.held. A resting OCO leg
-- owns its order lock and the plan only owns the additional price buffer.
-- The per-source ordinal gives each source a distinct cursor, including
-- the principal order and its separately locked proceeds.
SELECT uid AS owner, seq*16+1 AS ordinal, 'order' AS kind, id AS origin, wallet,
       CASE WHEN venue='perp' OR side='buy' THEN 'USDT' ELSE symbol END AS asset,
       reserve AS amount, symbol, side, created, state='open' AS live
FROM orders
UNION ALL
SELECT uid,seq*16+2,'condition',id,wallet,CASE side WHEN 'buy' THEN 'USDT' ELSE symbol END,
       reserve,symbol,side,created_ms/1000,state IN ('armed','queued','working')
FROM spot_plans
UNION ALL
SELECT l.owner,l.seq*16+3,'proceeds',l.working_id,l.wallet,l.symbol,
       p.secured,l.symbol,l.side,l.created_ms/1000,p.distributed=0
FROM spot_order_lists l JOIN spot_list_proceeds p ON p.working_id=l.working_id
UNION ALL
SELECT buyer,rowid*16+4,'position',id,'futures','USDT',long_margin,symbol,'long',created,state='open'
FROM contracts
UNION ALL
SELECT seller,rowid*16+5,'position',id,'futures','USDT',short_margin,symbol,'short',created,state='open'
FROM contracts
UNION ALL
SELECT owner,seq*16+6,'convert',id,pay_wallet,source,quantity,target,'',created_ms/1000,state='active'
FROM convert_plans WHERE mode='limit'
UNION ALL
SELECT owner,rowid*16+7,'ad',id,'funding','USDT',remaining,'','sell',created,active
FROM ads WHERE side='sell'
UNION ALL
SELECT seller,rowid*16+8,'escrow',id,'funding','USDT',quantity,'','sell',created,
       state IN ('pending','paid','disputed')
FROM p2p_orders
UNION ALL
SELECT uid,seq*16+9,'withdrawal',id,'withdrawal',asset,amount+fee,'','',created,
       state IN ('review','sign','broadcast')
FROM withdrawals
UNION ALL
-- A merchant may exit and pledge again. The first positive movement
-- after a zero balance is the anchor for this pledge only. Pending claims
-- and express guarantees share this collateral and never add another lock.
SELECT m.uid,m.seq*16+10,'bond',CAST(m.seq AS TEXT),'merchant_bond','USDT',
       (SELECT n.held_after FROM movements n WHERE n.uid=m.uid AND n.wallet=m.wallet AND n.asset=m.asset
          ORDER BY n.seq DESC LIMIT 1),'','',m.created,
       NOT EXISTS(SELECT 1 FROM movements z WHERE z.uid=m.uid AND z.wallet=m.wallet AND z.asset=m.asset
                    AND z.seq>m.seq AND z.held_after=0)
FROM movements m WHERE m.wallet='merchant_bond' AND m.asset='USDT'
   AND m.held_delta>0 AND m.held_after=m.held_delta
