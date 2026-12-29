# WK3 synthetic fixture

`wk3-aq.synthetic.bin` uses the independent AQ encoder at WeatherKit PR #108 commit `a1defe6465ca5098bfce32d1574c1e2ddf2af4e2`. It contains AQ at root 0 and opaque table products at roots 1, 2, 3, 4, 5, 9, 14, and 17. All values are synthetic; this is not an official Apple capture.

The tests assert literal wire values and preservation of the complete original arena. Non-AQ products are deliberately opaque and must not be interpreted as supported WK3 weather products.

`wk2-weather.synthetic.bin` and `wk3-weather.synthetic.bin` are checked-in
synthetic fixtures. They use fabricated coordinates and observations. The WK3
fixture also provides daily and hourly timeline entries, and tests can
introduce an unknown condition enum into a copy without changing the fixture.
Both files were regenerated from the locked SDK at NSRingo/WeatherKit
`v4.0.0` and matched the existing bytes. The differential suite builds a
separate WK3 sample with a populated `weatherEvents` root to verify passthrough.

Use `scripts/generate-test-fixtures.mjs` with a clean official checkout when
refreshing the WK2 and WK3 weather samples during a compatibility audit.
