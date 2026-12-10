/* Prints gps-sdr-sim's own values, for tests/data/reference.txt. See README.md. */
#define main gpssim_main
#include "gpssim.c"
#undef main


int main(int argc, char **argv)
{
	static ephem_t eph[EPHEM_ARRAY_SIZE][MAX_SAT];
	static ionoutc_t ion;
	datetime_t t = {2022, 1, 1, 0, 30, 0.0};
	gpstime_t g;
	double llh[3] = {35.681298 / R2D, 139.766247 / R2D, 10.0}, xyz[3];

	readRinexNavAll(eph, &ion, argv[1]);
	ion.enable = TRUE;
	ion.leapen = FALSE;
	date2gps(&t, &g);
	llh2xyz(llh, xyz);
	printf("time %d %.0f\n", g.week, g.sec);
	printf("site %.6f %.6f %.6f\n", xyz[0], xyz[1], xyz[2]);

	for (int sv = 0; sv < MAX_SAT; sv++) {
		double pos[3], vel[3], clk[2];
		range_t rho;
		channel_t chan = {0};

		if (!eph[0][sv].vflg)
			continue;
		satpos(eph[0][sv], g, pos, vel, clk);
		printf("sat %d %.6f %.6f %.6f %.15e\n", sv + 1, pos[0], pos[1], pos[2], clk[0]);

		computeRange(&rho, eph[0][sv], &ion, g, xyz);
		if (rho.azel[1] > 5.0 / R2D)
			printf("range %d %.9f %.9f %.6f %.6f %.6f\n", sv + 1, rho.azel[0], rho.azel[1],
			       rho.d, rho.range, rho.iono_delay);

		/* The frame after the saved previous subframe starts at g. */
		eph2sbf(eph[0][sv], ion, chan.sbf);
		generateNavMsg(g, &chan, 1);
		for (int sbf = 1; sbf <= 4; sbf++) {
			printf("words %d %d", sv + 1, sbf);
			for (int w = 0; w < N_DWRD_SBF; w++)
				printf(" %08lx", chan.dwrd[sbf * N_DWRD_SBF + w]);
			printf("\n");
		}
	}
	return 0;
}
