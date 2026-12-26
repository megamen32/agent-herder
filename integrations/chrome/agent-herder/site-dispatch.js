  if (provider === "zai") {
    if (op === "list") {
      const result = await listZaiChats(params.scope, params.authenticate);
      if (Array.isArray(result.chats)) {
        result.chats = result.chats.slice(0, params.limit).map(row => ({ id: row?.id }));
      }
      return result;
    }
    if (["account", "blank", "open", "activity", "recovery", "read",
      "prepare", "click", "receipt", "cancel", "attachment"].includes(op)) {
      return zaiPage({ ...params, op }, zaiFiles, zaiStop);
    }
  }
  throw new Error("unsupported_page_operation");
