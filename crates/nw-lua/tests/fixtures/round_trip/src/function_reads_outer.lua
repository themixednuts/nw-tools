local on = a
do
  local on = function() return on end
  b(on)
end
local rec
rec = function() return rec end
print(on)
