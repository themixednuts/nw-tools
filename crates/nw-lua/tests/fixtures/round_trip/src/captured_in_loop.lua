for i = 1, 3 do
  local v = i * 2
  t[i] = function() v = v + 1 return v end
  if v > 4 then break end
end
local u = t
return function() return u end
