#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <unistd.h>
int main(int argc, char **argv){
 if (getuid()!=10001 || argc!=4 || strcmp(argv[1],"--wallet-file") || strcmp(argv[2],"/home/npn/operator.npn-wallet") || strcmp(argv[3],"start")) return 5;
 if(getenv("HTTP_PROXY") || getenv("DOCKER_CONTEXT") || getenv("NPN_FAKE_SECRET") || getenv("HTTPS_PROXY")) return 6;
 char *url=getenv("KORA_REDIS_URL");
 if(!url || !strstr(url,"@127.0.0.1:6379")) return 7;
 if(access("/home/npn/qa-note",F_OK)) {
  FILE *fp=fopen("/home/npn/qa-note","w");if(!fp)return 8;fclose(fp);puts("New profile");
 }else puts("Recovered profile");
 puts("Fixture ready");
 fflush(stdout);
 char line[5];
 if(!fgets(line,sizeof(line),stdin))return 9;
 puts("Clean exit");
 return 0;
}
