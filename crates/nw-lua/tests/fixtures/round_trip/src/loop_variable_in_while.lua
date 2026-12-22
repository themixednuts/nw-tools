for k, v in pairs(t) do
  while a do v = b if v then c() end end
  t[v] = function() return k end
end
