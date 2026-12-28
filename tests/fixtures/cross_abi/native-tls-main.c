#include <pthread.h>

extern _Thread_local double total;
_Thread_local double increment = 0.5;
extern double step(int, ...);

static void *worker(void *error) {
    if (total != 0 || increment != 0.5) return error;
    increment = 3;
    return step(2, 1.75, 2.25) == 7 ? 0 : error;
}

int main(void) {
    pthread_t thread;
    void *result;
    if (total != 2) return 1;
    if (pthread_create(&thread, 0, worker, &thread)) return 2;
    if (pthread_join(thread, &result) || result) return 3;
    if (total != 2 || increment != 0.5) return 4;
    return step(2, 1.25, 0.25) == 4 ? 0 : 5;
}
