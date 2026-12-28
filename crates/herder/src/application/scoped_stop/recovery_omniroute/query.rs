//! Quota SQL for the OmniRoute database.

pub(super) const QUOTA_SQL: &str = r#"
    SELECT k.is_active = 1 AND k.is_banned = 0 AND k.revoked_at IS NULL
        AND k.model_access_mode = 'restricted'
        AND k.auto_resolve = 0 AND k.forced_model IS NULL
        AND (k.allowed_quotas IS NULL OR
             (json_type(k.allowed_quotas) = 'array' AND json_array_length(k.allowed_quotas) = 0))
        AND (k.blocked_models IS NULL OR (
            json_type(k.blocked_models) = 'array' AND NOT EXISTS (
                SELECT 1 FROM json_each(k.blocked_models) AS blocked
                WHERE blocked.type <> 'text'
                   OR ?4 GLOB trim(blocked.value) OR ?5 GLOB trim(blocked.value)
            )
        ))
        AND NOT EXISTS (
            SELECT 1 FROM combos
            WHERE id = ?4 OR name = ?4 COLLATE NOCASE
        )
        AND NOT EXISTS (
            SELECT 1 FROM model_combo_mappings AS m JOIN combos AS combo ON combo.id = m.combo_id
            WHERE m.enabled = 1 AND ?4 GLOB lower(m.pattern)
        )
        AND NOT EXISTS (
            SELECT 1 FROM reasoning_routing_rules AS r
            WHERE r.enabled = 1 AND r.target_kind IN ('model', 'combo')
              AND (r.scope = 'global' OR r.api_key_id = k.id OR r.connection_id = p.id)
              AND (r.model_pattern IS NULL OR r.model_pattern = ''
                   OR ?4 GLOB lower(r.model_pattern) OR ?5 GLOB lower(r.model_pattern))
        )
        AND NOT EXISTS (
            SELECT 1 FROM key_value AS s
            WHERE s.namespace = 'settings' AND CASE s.key
                WHEN 'stripModelPrefix' THEN json_type(s.value) = 'true'
                WHEN 'taskRouting' THEN json_extract(json_extract(s.value, '$'), '$.enabled') = 1
                WHEN 'webSearchRouteModel' THEN length(trim(json_extract(s.value, '$'))) > 0
                ELSE 0
            END
        ),
        k.expires_at, k.allowed_connections, k.allowed_models, cache.value
    FROM api_keys AS k
    JOIN provider_connections AS p ON p.id = ?3 AND p.provider = ?2 AND p.is_active = 1
    LEFT JOIN key_value AS cache ON cache.namespace = 'providerLimitsCache' AND cache.key = p.id
    WHERE k.key_hash = ?1
"#;
