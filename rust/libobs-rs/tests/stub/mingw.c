/* What libobs takes from Microsoft's compiler and library, and MinGW lacks. The callers
 * have no declarations, and so expect `int`. */

struct timespec;

int timespec_get(struct timespec *now, int base)
{
	(void)now;
	return base;
}

int __iso_volatile_load8(const volatile char *value)
{
	return __atomic_load_n(value, __ATOMIC_ACQUIRE);
}

int __iso_volatile_load32(const volatile int *value)
{
	return __atomic_load_n(value, __ATOMIC_ACQUIRE);
}

int _InterlockedExchange8(volatile char *value, char new_value)
{
	return __atomic_exchange_n(value, new_value, __ATOMIC_SEQ_CST);
}
