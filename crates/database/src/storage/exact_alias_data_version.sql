WITH version(v) AS (SELECT * FROM pragma_data_version)
SELECT CAST(v AS INTEGER) AS "version!: i64" FROM version
