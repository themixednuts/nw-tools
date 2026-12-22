-- `goto` is a name in Lua 5.1.
local object = {}
function object:goto(place) self.goto = place return place end
object:goto(1)
goto = object.goto
