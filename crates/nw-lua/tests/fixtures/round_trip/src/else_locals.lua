local function f(a, v)
  if a then g(a) return end
  local v = v + 1
  h(v)
end
local function k(a, v)
  if a then return else local v = a h(v) end
  h(v)
end
f(k)
