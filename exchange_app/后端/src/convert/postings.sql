WITH expected(ref,uid,wallet,asset,reason,df,dh) AS (
 SELECT id,owner,pay_wallet,source,'闪兑支付',CASE WHEN mode='limit' THEN 0 ELSE -pay END,CASE WHEN mode='limit' THEN -pay ELSE 0 END FROM convert_fills
 UNION ALL SELECT id,owner,receive_wallet,target,'闪兑到账',receive,0 FROM convert_fills
 UNION ALL SELECT id,dealer,'convert_inventory',source,'闪兑库存收入',pay,0 FROM convert_fills
 UNION ALL SELECT id,dealer,'convert_inventory',target,'闪兑库存支出',-receive,0 FROM convert_fills
 UNION ALL SELECT id,owner,pay_wallet,source,'闪兑限价冻结',-quantity,quantity FROM convert_plans WHERE mode='limit'
 UNION ALL SELECT id,owner,pay_wallet,source,'闪兑限价退回',quantity,-quantity FROM convert_plans WHERE mode='limit' AND state IN('cancelled','expired','restricted')
 UNION ALL SELECT id,owner,CASE direction WHEN 'add' THEN 'funding' ELSE 'convert_inventory' END,asset,'闪兑库存划出',-quantity,0 FROM convert_inventory_moves
 UNION ALL SELECT id,owner,CASE direction WHEN 'add' THEN 'convert_inventory' ELSE 'funding' END,asset,'闪兑库存划入',quantity,0 FROM convert_inventory_moves
), actual(ref,uid,wallet,asset,reason,df,dh) AS (
 SELECT ref,uid,wallet,asset,reason,free_delta,held_delta FROM movements WHERE reason IN('闪兑支付','闪兑到账','闪兑库存收入','闪兑库存支出','闪兑限价冻结','闪兑限价退回','闪兑库存划出','闪兑库存划入')
), entries AS (SELECT *,1 sign FROM expected UNION ALL SELECT *,-1 FROM actual)
SELECT COUNT(*) FROM (SELECT 1 FROM entries GROUP BY ref,uid,wallet,asset,reason,df,dh HAVING SUM(sign)<>0)
