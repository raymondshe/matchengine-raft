"""Restore the pre-delivery schema in an isolated migration fixture. Preserve every historical wallet entry."""
def before_deliveries(db):
    # Historical fills have no delivery journal from which to fund an OPO.
    # This fixture also runs an ordinary fill with the current matcher before restarting.
    if db.execute("SELECT 1 FROM sqlite_schema WHERE name='spot_list_proceeds'").fetchone():
        assert not db.execute("SELECT 1 FROM spot_list_proceeds LIMIT 1").fetchone()
        for name, in db.execute("SELECT name FROM sqlite_schema WHERE type='trigger' AND name GLOB 'spot_proceeds_*'").fetchall():
            db.execute(f'DROP TRIGGER "{name}"')
        db.execute("DROP VIEW IF EXISTS spot_proceeds_entitlements")
    for kind in ('trigger', 'view', 'index'):
        names = db.execute("SELECT name FROM sqlite_schema WHERE type=? AND name GLOB 'spot_delivery_*'", (kind,)).fetchall()
        for name, in names:
            db.execute(f'DROP {kind} "{name}"')
    for table in ('spot_delivery_pending', 'spot_delivery_repayments', 'spot_deliveries', 'spot_delivery_epoch'):
        db.execute('DROP TABLE ' + table)
