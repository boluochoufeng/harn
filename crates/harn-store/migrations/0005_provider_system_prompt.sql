-- NULL leaves the agent's native system prompt unchanged.
ALTER TABLE provider_instances ADD COLUMN system_prompt_append TEXT;
