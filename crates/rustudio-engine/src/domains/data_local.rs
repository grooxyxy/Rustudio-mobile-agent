//! Legacy in-memory DataStores, isolated for explicit local testing.
pub const SOURCE: &str = r###"local local_mode, create, set_props = ...
local M = __rs_lua_methods
---------------------------------------------------------- DataStoreService
-- Explicit local test mode only; never used as a successful live backend.
local stores = {}
local states = setmetatable({}, { __mode = "k" }) -- DataStore Instance -> state
local warned_store = false
local function copy(v, depth)
    if type(v) ~= "table" or (depth or 0) > 32 then return v end
    local t = {}
    for k, x in pairs(v) do t[k] = copy(x, (depth or 0) + 1) end
    return t
end
local DataStore = {}
DataStore.__index = DataStore
-- Standard stores keep Studio's per-key record (value, version, times, user
-- ids, metadata) and answer with a DataStoreKeyInfo, as the cloud backend
-- (data_store.rs) does: ProfileStore's session start needs `key_info` from
-- UpdateAsync, and without it a game never spawned the player
-- (2026-11-21). Ordered stores return values only, as in Studio.
local entries = setmetatable({}, { __mode = "k" }) -- store -> key -> record
local infos = setmetatable({}, { __mode = "k" }) -- DataStoreKeyInfo -> {metadata, ids}
local version_n = 0
local function now_ms() if DateTime then return DateTime.now().UnixTimestampMillis end return math.floor(os.time() * 1000) end
local function state(self) return assert(states[self], "DataStore handle is unavailable") end
local function make_obj(class, props)
    if create then
        local o = create(class)
        if set_props and props then set_props(o, props) end
        return o
    end
    return props
end
local function record(self, key)
    entries[self] = entries[self] or {}
    return entries[self][tostring(key)]
end
local function key_info(rec)
    if not rec or not create then return nil end
    local o = create("DataStoreKeyInfo")
    if set_props then set_props(o, { Version = rec.version, CreatedTime = rec.created, UpdatedTime = rec.updated }) end
    infos[o] = { metadata = copy(rec.metadata or {}), ids = copy(rec.ids or {}) }
    return o
end
local function write(self, key, value, ids, metadata)
    local s = state(self)
    key = tostring(key)
    entries[self] = entries[self] or {}
    local rec = entries[self][key]
    local t = now_ms()
    version_n += 1
    local version = string.format("%016X.%010d.%016X.01", t, version_n, t)
    if rec then
        rec.version, rec.updated = version, t
    else
        rec = { version = version, created = t, updated = t }
        entries[self][key] = rec
    end
    rec.ids = copy(ids or {})
    rec.metadata = copy(metadata or {})
    s.data[key] = copy(value)
    s.updated = t
    return rec
end
local function options_metadata(options)
    if typeof(options) == "Instance" then
        local ok, m = pcall(function() return options:GetMetadata() end)
        if ok then return m end
    end
    return nil
end
local priorMetadata, priorUserIds = M.GetMetadata, M.GetUserIds
M.GetMetadata = function(self, ...)
    if infos[self] then return copy(infos[self].metadata) end
    if priorMetadata then return priorMetadata(self, ...) end
    error("DataStoreKeyInfo has no metadata", 0)
end
M.GetUserIds = function(self, ...)
    if infos[self] then return copy(infos[self].ids) end
    if priorUserIds then return priorUserIds(self, ...) end
    error("DataStoreKeyInfo has no user ids", 0)
end
function DataStore:GetAsync(key)
    local s = state(self)
    local value = copy(s.data[tostring(key)])
    if s.ordered or value == nil then return value end
    return value, key_info(record(self, key))
end
local function notify(self, key, value)
    local s = state(self)
    local event = s.events and s.events[tostring(key)]
    if event then event:Fire(copy(value)) end
end
function DataStore:SetAsync(key, value, ids, options)
    local s = state(self)
    if s.ordered then
        s.data[tostring(key)] = copy(value)
        s.updated = now_ms()
        notify(self, key, value)
        return
    end
    local rec = write(self, key, value, ids, options_metadata(options))
    notify(self, key, value)
    return rec.version
end
function DataStore:OnUpdate(key, callback)
    local s = state(self)
    s.events = s.events or {}
    key = tostring(key)
    if not s.events[key] then s.events[key] = Instance.new('BindableEvent') end
    local connection = s.events[key].Event:Connect(function(v) callback(copy(v)) end)
    if s.data[key] ~= nil then
        local value = copy(s.data[key])
        task.defer(function() if connection.Connected then callback(value) end end)
    end
    return connection
end
function DataStore:BatchGetAsync(keys)
    local s = state(self)
    if not s.ordered then error('{"errorType":"BatchGetUnsupportedOperation","errorMessage":"BatchGetAsync is not supported.","callbackMessage":"BatchGetAsync is not supported."}', 0) end
    if #keys == 0 then error('OrderedDataStore BatchGetAsync keys array cannot be empty.', 0) end
    if #keys > 100 then error('OrderedDataStore BatchGetAsync exceeded the 100 key limit.', 0) end
    local out = {}
    for _, key in ipairs(keys) do
        if type(key) ~= 'string' then error('513: Attribute keys format is invalid', 0) end
        if s.data[key] ~= nil then out[key] = { value = copy(s.data[key]) } end
    end
    return out
end
function DataStore:UpdateAsync(key, fn)
    local s = state(self)
    local current = copy(s.data[tostring(key)])
    if s.ordered then
        local new = fn(current)
        if new ~= nil then
            s.data[tostring(key)] = copy(new)
            s.updated = now_ms()
            notify(self, key, new)
        end
        return new
    end
    local rec = record(self, key)
    local new, ids, metadata = fn(current, current ~= nil and key_info(rec) or nil)
    -- nil cancels the update: nothing is written, nothing comes back.
    if new == nil then return nil end
    ids = ids or (rec and rec.ids)
    metadata = metadata or (rec and rec.metadata)
    rec = write(self, key, new, ids, metadata)
    notify(self, key, new)
    return copy(new), key_info(rec)
end
function DataStore:IncrementAsync(key, delta, user_ids, options)
    local s = state(self)
    local k = tostring(key)
    local v = (tonumber(s.data[k]) or 0) + (tonumber(delta) or 1)
    if s.ordered then
        s.data[k] = v
        s.updated = now_ms()
        notify(self, key, v)
        return v
    end
    local rec = write(self, key, v, user_ids, options_metadata(options))
    notify(self, key, v)
    return v, key_info(rec)
end
function DataStore:RemoveAsync(key)
    local s = state(self)
    local k = tostring(key)
    local old = s.data[k]
    local rec = not s.ordered and record(self, key) or nil
    s.data[k] = nil
    s.updated = now_ms()
    notify(self, key, nil)
    if rec then entries[self][k] = nil end
    if s.ordered or old == nil then return old end
    return old, key_info(rec)
end
function DataStore:GetSortedAsync(ascending, page_size, min_value, max_value)
    local s = state(self)
    local size = page_size == nil and 50 or tonumber(page_size)
    if size == nil or size % 1 ~= 0 or size < 1 or size > 100 then
        error("Invalid page size", 0)
    end
    local min_v = tonumber(min_value)
    local max_v = tonumber(max_value)
    local rows = {}
    for k, v in pairs(s.data) do
        local nv = tonumber(v)
        if (min_v == nil or (nv ~= nil and nv >= min_v))
            and (max_v == nil or (nv ~= nil and nv <= max_v)) then
            table.insert(rows, { key = k, value = v })
        end
    end
    table.sort(rows, function(a, b)
        local x, y = tonumber(a.value) or 0, tonumber(b.value) or 0
        if ascending then return x < y end
        return x > y
    end)
    -- A real DataStorePages through the shared Pages (src/domains/pages.rs).
    local pages = {}
    for i = 1, #rows, size do
        local page = {}
        for j = i, math.min(i + size - 1, #rows) do table.insert(page, rows[j]) end
        table.insert(pages, page)
    end
    return __rs_pages_list("DataStorePages", pages)
end
function DataStore:ListKeysAsync(prefix, page_size, cursor, exclude_deleted)
    local s = state(self)
    prefix = prefix ~= nil and tostring(prefix) or ""
    local size = page_size == nil and 50 or tonumber(page_size)
    if size == nil or size % 1 ~= 0 or size < 0 or size > 100 then
        error("Invalid page size", 0)
    end
    if size == 0 then size = 50 end
    local start_after = (type(cursor) == "string" and cursor ~= "") and cursor or nil
    local keys = {}
    for k, _ in pairs(s.data) do
        if (prefix == "" or string.sub(k, 1, #prefix) == prefix)
            and (start_after == nil or k > start_after) then
            table.insert(keys, k)
        end
    end
    table.sort(keys)
    local pages, cursors = {}, {}
    for i = 1, #keys, size do
        local page = {}
        local last_idx = math.min(i + size - 1, #keys)
        for j = i, last_idx do
            table.insert(page, make_obj("DataStoreKey", { KeyName = keys[j] }))
        end
        table.insert(pages, page)
        table.insert(cursors, last_idx < #keys and keys[last_idx] or "")
    end
    local page_props = { Cursor = cursors[1] or "" }
    local o = __rs_pages_list("DataStoreKeyPages", pages, function(idx)
        page_props.Cursor = cursors[idx] or ""
    end)
    if set_props then set_props(o, page_props) end
    return o
end
local function wrap(name, fn)
    local prior = M[name]
    M[name] = function(self, ...)
        if states[self] then return fn(self, ...) end
        if prior then return prior(self, ...) end
        error("Unsupported " .. name .. " receiver", 0)
    end
end
for name, fn in pairs(DataStore) do
    if name ~= "__index" and type(fn) == "function" then
        wrap(name, fn)
    end
end
local function get_store(name, scope, is_ordered)
    if not warned_store then
        warned_store = true
        warn("DataStores in rustudio keep data in memory for this play session only")
    end
    local raw_name = tostring(name)
    local store_name = is_ordered and ("ordered:" .. raw_name) or raw_name
    local store_scope = tostring(scope or "global")
    local key = store_name .. "/" .. store_scope
    if not stores[key] then
        local obj = create and create(is_ordered and "OrderedDataStore" or "DataStore") or setmetatable({}, DataStore)
        local t = now_ms()
        states[obj] = {
            name = store_name,
            raw_name = raw_name,
            scope = store_scope,
            ordered = is_ordered == true,
            data = {},
            created = t,
            updated = t,
        }
        stores[key] = obj
    end
    return stores[key]
end
-- Like Studio: an unpublished place (PlaceId 0) can't use DataStores.
-- The message has no position, as an engine error (Studio: "DataStore
-- unavailable: You must publish …" from a pcall).
local function published()
    if local_mode then return end
    if (tonumber(game.PlaceId) or 0) == 0 then
        error("You must publish this place to the web to access DataStore.", 0)
    end
    error("rustudio: session DataStore backend is not implemented", 0)
end
function M.GetDataStore(self, name, scope) published() return get_store(name, scope, false) end
function M.GetGlobalDataStore(self) published() return get_store("__global", "global", false) end
function M.GetOrderedDataStore(self, name, scope) published() return get_store(name, scope, true) end
function M.ListDataStoresAsync(self, prefix, page_size, cursor)
    published()
    prefix = prefix ~= nil and tostring(prefix) or ""
    local size = page_size == nil and 50 or tonumber(page_size)
    if size == nil or size % 1 ~= 0 or size < 0 or size > 100 then
        error("Invalid page size", 0)
    end
    if size == 0 then size = 50 end
    local start_after = (type(cursor) == "string" and cursor ~= "") and cursor or nil
    local by_name = {}
    for _, obj in pairs(stores) do
        local s = states[obj]
        if s and not s.ordered and s.raw_name ~= "__global" then
            local existing = by_name[s.raw_name]
            if not existing then
                by_name[s.raw_name] = { name = s.raw_name, created = s.created, updated = s.updated }
            else
                if s.created < existing.created then existing.created = s.created end
                if s.updated > existing.updated then existing.updated = s.updated end
            end
        end
    end
    local names_list = {}
    for name, _ in pairs(by_name) do
        if (prefix == "" or string.sub(name, 1, #prefix) == prefix)
            and (start_after == nil or name > start_after) then
            table.insert(names_list, name)
        end
    end
    table.sort(names_list)
    local pages, cursors = {}, {}
    for i = 1, #names_list, size do
        local page = {}
        local last_idx = math.min(i + size - 1, #names_list)
        for j = i, last_idx do
            local info = by_name[names_list[j]]
            table.insert(page, make_obj("DataStoreInfo", {
                DataStoreName = info.name,
                CreatedTime = info.created,
                UpdatedTime = info.updated,
            }))
        end
        table.insert(pages, page)
        table.insert(cursors, last_idx < #names_list and names_list[last_idx] or "")
    end
    local page_props = { Cursor = cursors[1] or "" }
    local o = __rs_pages_list("DataStoreListingPages", pages, function(idx)
        page_props.Cursor = cursors[idx] or ""
    end)
    if set_props then set_props(o, page_props) end
    return o
end

"###;
