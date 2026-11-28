#include "lwip_port.h"
#include "lwip/etharp.h"
#include "lwip/ethip6.h"
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/uio.h>
#include <unistd.h>

/* Each RX frame stays owned by lwIP until its last pbuf reference is released. */
struct frame {
    struct pbuf_custom custom;
    unsigned char bytes[1514];
    int used;
};
static struct frame frames[24];

static void release(struct pbuf *p) {
    ((struct frame *)p)->used = 0;
}

static err_t output(struct netif *net, struct pbuf *p) {
    struct iovec iov[64];
    int count = 0;
    for (struct pbuf *part = p; part; part = part->next) {
        if (count == 64) return ERR_BUF;
        iov[count++] = (struct iovec){part->payload, part->len};
    }
    ssize_t n = writev(STDIN_FILENO, iov, count);
    if (n < 0 && errno == EAGAIN) return ERR_MEM;
    if (n != p->tot_len) abort();
    return ERR_OK;
}

err_t host_netif_init(struct netif *net) {
    const u8_t mac[] = {2, 0, 0, 0xde, 0xad, 1};
    memcpy(net->hwaddr, mac, sizeof(mac));
    net->hwaddr_len = sizeof(mac);
    net->name[0] = 'e';
    net->name[1] = 't';
    net->mtu = net->mtu6 = 1500;
    net->flags = NETIF_FLAG_ETHERNET | NETIF_FLAG_ETHARP | NETIF_FLAG_BROADCAST;
    net->output = etharp_output;
    net->output_ip6 = ethip6_output;
    net->linkoutput = output;
    return ERR_OK;
}

static inline void input_burst(struct netif *net, unsigned budget) {
    for (unsigned i = 0; budget == 0 || i < budget; i++) {
        struct frame *f = NULL;
        for (unsigned i = 0; i < sizeof(frames) / sizeof(frames[0]); i++) {
            if (!frames[i].used) { f = &frames[i]; break; }
        }
        if (!f) return;
        ssize_t n = read(STDIN_FILENO, f->bytes, sizeof(f->bytes));
        if (n < 0 && errno == EAGAIN) return;
        if (n <= 0) abort();
        f->used = 1;
        f->custom.custom_free_function = release;
        struct pbuf *p = pbuf_alloced_custom(PBUF_RAW, n, PBUF_REF, &f->custom, f->bytes, sizeof(f->bytes));
        if (!p) abort();
        if (net->input(p, net) != ERR_OK) pbuf_free(p);
    }
}

void host_input(struct netif *net) {
    input_burst(net, 0);
}

void host_input_bounded(struct netif *net, unsigned budget) {
    input_burst(net, budget);
}
