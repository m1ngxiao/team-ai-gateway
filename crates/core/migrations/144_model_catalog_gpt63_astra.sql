-- Model and route rows are inserted transactionally from the frozen built-in seed.
INSERT INTO model_catalog_v2_meta(key, value)
VALUES('gpt63_astra_catalog_revision', '2026-12-12-verified')
ON CONFLICT(key) DO UPDATE SET value = excluded.value;

INSERT INTO model_catalog_v2_meta(key, value)
VALUES('gpt63_astra_price_source', 'https://developers.openai.com/api/docs/models/gpt-6.3-astra')
ON CONFLICT(key) DO UPDATE SET value = excluded.value;
