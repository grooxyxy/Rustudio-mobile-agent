#include "luacodegen.h"

int luau_codegen_supported()
{
    return 0;
}

void luau_codegen_create(lua_State* L)
{
    (void)L;
}

void luau_codegen_compile(lua_State* L, int idx)
{
    (void)L;
    (void)idx;
}

void luau_codegen_compile_native(lua_State* L, int idx)
{
    (void)L;
    (void)idx;
}
