local l0 = f()
if l0 and l0 then
	l0 = a and b
end
while l0 do
	local l1 = {}
	l1 = l0 and (a and l0 or l1)
	l0 = l1
end
