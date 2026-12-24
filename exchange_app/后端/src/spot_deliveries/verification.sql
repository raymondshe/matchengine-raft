-- Subtract the fractional-price contribution before dividing by quantity.
-- No intermediate exceeds a signed wallet amount, even for an invalid large price.
CREATE VIEW IF NOT EXISTS {view} AS
 WITH money AS (SELECT seq,venue,symbol,buy,sell,price,quantity,
   (quantity/100000000)*(price%100000000) + ((quantity%100000000)*(price%100000000))/100000000 fractional_quote FROM fills)
 SELECT d.fill_seq FROM {source} d CROSS JOIN money f ON f.seq=d.fill_seq
 CROSS JOIN orders b ON b.id=f.buy CROSS JOIN orders s ON s.id=f.sell
 CROSS JOIN movements bc ON bc.seq=d.buy_cash CROSS JOIN movements ba ON ba.seq=d.buy_coin
 CROSS JOIN movements sa ON sa.seq=d.sell_coin CROSS JOIN movements sc ON sc.seq=d.sell_cash
 WHERE f.venue='spot' AND f.price>0 AND f.quantity>0 AND b.venue=f.venue AND s.venue=f.venue
 AND b.symbol=f.symbol AND s.symbol=f.symbol AND b.side='buy' AND s.side='sell' AND b.uid<>s.uid
 AND b.wallet IN ('spot','margin:'||f.symbol) AND s.wallet IN ('spot','margin:'||f.symbol)
 AND bc.ref=d.journal AND ba.ref=d.journal AND sa.ref=d.journal AND sc.ref=d.journal
 AND bc.reason='买入成交扣款' AND ba.reason='买入成交交割' AND sa.reason='卖出成交交割' AND sc.reason='卖出成交到账'
 AND bc.uid=b.uid AND ba.uid=b.uid AND sc.uid=s.uid AND sa.uid=s.uid
 AND bc.wallet=b.wallet AND ba.wallet=b.wallet AND sc.wallet=s.wallet AND sa.wallet=s.wallet
 AND bc.asset='USDT' AND sc.asset='USDT' AND ba.asset=f.symbol AND sa.asset=f.symbol
 AND sc.free_delta>0 AND sc.held_delta=0 AND sc.free_delta>=f.fractional_quote
 AND (sc.free_delta-f.fractional_quote)/f.quantity=f.price/100000000
 AND (sc.free_delta-f.fractional_quote)%f.quantity=0
 AND bc.held_delta BETWEEN -9223372036854775807 AND -1 AND bc.free_delta>=0 AND bc.free_delta=-bc.held_delta-sc.free_delta
 AND ba.free_delta=f.quantity AND ba.held_delta=0 AND sa.free_delta=0 AND sa.held_delta=-f.quantity;
